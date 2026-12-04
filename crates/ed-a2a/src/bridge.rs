//! The in-process ACP client that sits between A2A and the agent.
//!
//! `ed_acp::serve` runs on one end of a [`Channel::duplex`]; this module is the client on the
//! other end. It advertises no `fs/*` or `terminal/*`, so the agent touches the local disk
//! itself. `session/update` notifications and `session/request_permission` requests are routed
//! to whichever A2A task owns the session.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agent_client_protocol::schema::v1::{
    CancelNotification, ClientCapabilities, ContentBlock, Implementation, InitializeRequest,
    NewSessionRequest, PromptRequest, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SelectedPermissionOutcome, SessionId, SessionNotification,
    SessionUpdate, StopReason, TextContent, ToolCallStatus,
};
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::{Agent, Channel, Client, ConnectionTo};
use ed_acp::{Profile, ServeOptions};
use tokio::sync::{mpsc, oneshot};

/// What a running turn reports to the A2A task that owns its session.
pub enum BridgeEvent {
    /// A chunk of the agent's reply.
    Text(String),
    /// A tool call started or changed.
    Tool {
        id: String,
        title: Option<String>,
        status: Option<ToolCallStatus>,
    },
    /// The agent needs the caller to approve a tool call. Dropping `answer` rejects it.
    Permission {
        title: String,
        options: Vec<(String, String)>,
        answer: oneshot::Sender<RequestPermissionOutcome>,
    },
}

type Routes = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<BridgeEvent>>>>;

pub struct Bridge {
    conn: ConnectionTo<Agent>,
    routes: Routes,
    workdir: PathBuf,
    _hang_up: oneshot::Sender<()>,
}

impl Bridge {
    /// Serve `profile` in-process and initialize it. `yolo` is the sessions' default
    /// auto-approve, the same flag as `--yolo` over stdio.
    pub async fn start(
        profile: Arc<dyn Profile>,
        yolo: bool,
        workdir: PathBuf,
    ) -> Result<Self, String> {
        let routes: Routes = Arc::default();
        // Tool call id to title: the permission request names the call only by id.
        let titles: Arc<Mutex<HashMap<String, String>>> = Arc::default();
        let (agent_end, client_end) = Channel::duplex();
        let opts = ServeOptions {
            yolo,
            surface: "acp",
        };
        tokio::spawn(async move {
            if let Err(e) = ed_acp::serve(profile, opts, agent_end).await {
                tracing::error!("agent stopped: {e}");
            }
        });

        let (ready_tx, ready_rx) = oneshot::channel::<Result<ConnectionTo<Agent>, String>>();
        let (hang_up, hung_up) = oneshot::channel::<()>();
        let client = Client
            .builder()
            .name("ed-a2a")
            .on_receive_notification(
                {
                    let routes = routes.clone();
                    let titles = titles.clone();
                    async move |n: SessionNotification, _cx| {
                        if let Some(event) = event_of(n.update) {
                            if let BridgeEvent::Tool {
                                id, title: Some(t), ..
                            } = &event
                            {
                                titles.lock().unwrap().insert(id.clone(), t.clone());
                            }
                            let tx = routes
                                .lock()
                                .unwrap()
                                .get(&n.session_id.to_string())
                                .cloned();
                            if let Some(tx) = tx {
                                let _ = tx.send(event);
                            }
                        }
                        Ok(())
                    }
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                {
                    let routes = routes.clone();
                    let titles = titles.clone();
                    async move |req: RequestPermissionRequest, responder, cx| {
                        let tx = routes
                            .lock()
                            .unwrap()
                            .get(&req.session_id.to_string())
                            .cloned();
                        let (answer, answered) = oneshot::channel();
                        let asked = tx.is_some_and(|tx| {
                            tx.send(BridgeEvent::Permission {
                                title: req.tool_call.fields.title.clone().unwrap_or_else(|| {
                                    titles
                                        .lock()
                                        .unwrap()
                                        .get(&req.tool_call.tool_call_id.to_string())
                                        .cloned()
                                        .unwrap_or_else(|| "a tool call".into())
                                }),
                                options: req
                                    .options
                                    .iter()
                                    .map(|o| (o.option_id.to_string(), o.name.clone()))
                                    .collect(),
                                answer,
                            })
                            .is_ok()
                        });
                        // Wait off the dispatch loop so updates keep flowing.
                        cx.spawn(async move {
                            let outcome = if asked {
                                answered
                                    .await
                                    .unwrap_or(RequestPermissionOutcome::Cancelled)
                            } else {
                                RequestPermissionOutcome::Cancelled
                            };
                            responder.respond(RequestPermissionResponse::new(outcome))
                        })
                    }
                },
                agent_client_protocol::on_receive_request!(),
            );
        tokio::spawn(async move {
            let result = client
                .connect_with(client_end, |conn: ConnectionTo<Agent>| async move {
                    let init = conn
                        .send_request(
                            InitializeRequest::new(ProtocolVersion::V1)
                                .client_capabilities(ClientCapabilities::new())
                                .client_info(Implementation::new(
                                    "ed-a2a",
                                    env!("CARGO_PKG_VERSION"),
                                )),
                        )
                        .block_task()
                        .await;
                    match init {
                        Ok(_) => {
                            let _ = ready_tx.send(Ok(conn));
                            let _ = hung_up.await;
                            Ok(())
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("agent failed to start: {e}")));
                            Err(e)
                        }
                    }
                })
                .await;
            if let Err(e) = result {
                tracing::warn!("agent connection ended: {e}");
            }
        });
        let conn = ready_rx
            .await
            .map_err(|_| "agent failed to start".to_string())??;
        Ok(Self {
            conn,
            routes,
            workdir,
            _hang_up: hang_up,
        })
    }

    /// A new ACP session in the working directory. Maps to one A2A `contextId`.
    pub async fn new_session(&self) -> Result<String, String> {
        let session = self
            .conn
            .send_request(NewSessionRequest::new(self.workdir.clone()))
            .block_task()
            .await
            .map_err(|e| e.to_string())?;
        Ok(session.session_id.to_string())
    }

    /// Send `events` this session's updates until [`Bridge::unroute`].
    pub fn route(&self, session: &str, events: mpsc::UnboundedSender<BridgeEvent>) {
        self.routes
            .lock()
            .unwrap()
            .insert(session.to_string(), events);
    }

    pub fn unroute(&self, session: &str) {
        self.routes.lock().unwrap().remove(session);
    }

    /// Run one turn to its stop reason.
    pub async fn prompt(&self, session: &str, text: String) -> Result<StopReason, String> {
        let request = PromptRequest::new(
            SessionId::new(session.to_string()),
            vec![ContentBlock::Text(TextContent::new(text))],
        );
        self.conn
            .send_request(request)
            .block_task()
            .await
            .map(|r| r.stop_reason)
            .map_err(|e| e.to_string())
    }

    pub fn cancel(&self, session: &str) {
        let _ = self
            .conn
            .send_notification(CancelNotification::new(SessionId::new(session.to_string())));
    }
}

fn event_of(update: SessionUpdate) -> Option<BridgeEvent> {
    match update {
        SessionUpdate::AgentMessageChunk(chunk) => match chunk.content {
            ContentBlock::Text(t) => Some(BridgeEvent::Text(t.text)),
            _ => None,
        },
        SessionUpdate::ToolCall(call) => Some(BridgeEvent::Tool {
            id: call.tool_call_id.to_string(),
            title: Some(call.title),
            status: Some(call.status),
        }),
        SessionUpdate::ToolCallUpdate(update) => Some(BridgeEvent::Tool {
            id: update.tool_call_id.to_string(),
            title: update.fields.title,
            status: update.fields.status,
        }),
        _ => None,
    }
}

/// An ACP outcome that selects `option_id`.
pub fn selected(option_id: String) -> RequestPermissionOutcome {
    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id))
}
