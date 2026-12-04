//! The HTTP side: the Agent Card and the JSON-RPC endpoint, with SSE for streaming.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use ed_acp::Profile;
use futures::stream::{self, Stream, StreamExt};
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::core::{Core, Settings};
use crate::types::*;

pub const A2A_VERSION: &str = "1.0";

/// Where and how an agent is served.
#[derive(Clone)]
pub struct A2aOptions {
    pub bind: SocketAddr,
    /// The URL callers reach this server at, advertised in the card. Defaults to `bind`.
    pub public_url: Option<String>,
    pub description: Option<String>,
    pub skills: Vec<AgentSkill>,
    /// Approve tool calls without asking the caller: the same switch as `--yolo` over ACP.
    pub auto_approve: bool,
    /// The directory every session works in.
    pub workdir: PathBuf,
    /// When set, callers must send `Authorization: Bearer <token>`.
    pub bearer_token: Option<String>,
}

impl Default for A2aOptions {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 9999)),
            public_url: None,
            description: None,
            skills: Vec::new(),
            auto_approve: false,
            workdir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            bearer_token: None,
        }
    }
}

#[derive(Clone)]
struct App {
    core: Arc<Core>,
    card: Arc<AgentCard>,
    token: Option<Arc<str>>,
}

/// Serve `profile` over A2A until the process stops.
pub async fn serve_http(profile: Arc<dyn Profile>, opts: A2aOptions) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(opts.bind)
        .await
        .map_err(|e| anyhow::anyhow!("cannot bind {}: {e}", opts.bind))?;
    let local = listener.local_addr()?;
    let mut opts = opts;
    opts.public_url
        .get_or_insert_with(|| format!("http://{local}"));
    let app = router(profile, opts).await?;
    tracing::info!("A2A listening on {local}");
    axum::serve(listener, app).await?;
    Ok(())
}

/// The A2A routes, for a caller that owns the listener.
pub async fn router(profile: Arc<dyn Profile>, opts: A2aOptions) -> anyhow::Result<Router> {
    let info = profile.info();
    let url = opts
        .public_url
        .clone()
        .unwrap_or_else(|| format!("http://{}", opts.bind));
    let card = AgentCard {
        name: info.display_name.to_string(),
        description: opts
            .description
            .clone()
            .unwrap_or_else(|| format!("{} over A2A.", info.display_name)),
        supported_interfaces: vec![AgentInterface {
            url: format!("{}/", url.trim_end_matches('/')),
            protocol_binding: "JSONRPC".into(),
            protocol_version: A2A_VERSION.into(),
        }],
        version: info.version.to_string(),
        capabilities: AgentCapabilities {
            streaming: true,
            push_notifications: false,
            extended_agent_card: false,
        },
        default_input_modes: vec!["text/plain".into()],
        default_output_modes: vec!["text/plain".into()],
        skills: if opts.skills.is_empty() {
            vec![AgentSkill {
                id: info.name.to_string(),
                name: info.display_name.to_string(),
                description: format!("Ask {} anything it has tools for.", info.display_name),
                tags: Vec::new(),
                examples: Vec::new(),
            }]
        } else {
            opts.skills.clone()
        },
    };
    let core = Core::start(
        profile,
        Settings {
            auto_approve: opts.auto_approve,
            workdir: opts.workdir.clone(),
        },
    )
    .await
    .map_err(|e| anyhow::anyhow!(e))?;
    let app = App {
        core,
        card: Arc::new(card),
        token: opts.bearer_token.map(Arc::from),
    };
    Ok(Router::new()
        .route("/.well-known/agent-card.json", get(card_handler))
        .route("/", post(rpc))
        .with_state(app))
}

async fn card_handler(State(app): State<App>) -> impl IntoResponse {
    axum::Json(app.card.as_ref().clone())
}

fn authorized(app: &App, headers: &HeaderMap) -> bool {
    let Some(token) = &app.token else {
        return true;
    };
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| t == token.as_ref())
}

async fn rpc(State(app): State<App>, headers: HeaderMap, body: Bytes) -> Response {
    if !authorized(&app, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let request: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return reply(
                &Value::Null,
                Err(RpcError::new(PARSE_ERROR, "invalid JSON")),
            );
        }
    };
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let valid_id = matches!(id, Value::Null | Value::String(_) | Value::Number(_));
    let method = request.get("method").and_then(Value::as_str);
    let (true, true, Some(method)) = (
        request.get("jsonrpc").and_then(Value::as_str) == Some("2.0"),
        valid_id,
        method,
    ) else {
        return reply(
            &id,
            Err(RpcError::new(INVALID_REQUEST, "not a JSON-RPC 2.0 request")),
        );
    };
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    match method {
        "SendStreamingMessage" => match start(&app, &params).await {
            Ok((task_id, rx)) => sse(app.core.clone(), id, task_id, None, rx),
            Err(e) => reply(&id, Err(e)),
        },
        "SubscribeToTask" => match task_id_of(&params)
            .and_then(|t| app.core.subscribe(&t).map(|s| (t, s)))
        {
            Ok((task_id, (snapshot, rx))) => sse(app.core.clone(), id, task_id, Some(snapshot), rx),
            Err(e) => reply(&id, Err(e)),
        },
        _ => {
            let result = unary(&app, method, params).await;
            reply(&id, result)
        }
    }
}

async fn unary(app: &App, method: &str, params: Value) -> Result<Value, RpcError> {
    match method {
        "SendMessage" => {
            let returns_immediately = params["configuration"]["returnImmediately"]
                .as_bool()
                .unwrap_or(false)
                || params["configuration"]["blocking"].as_bool() == Some(false);
            let (task_id, rx) = start(app, &params).await?;
            let task = if returns_immediately {
                app.core.get(&task_id, None)
            } else {
                app.core.settle(&task_id, rx).await
            };
            let task = task.ok_or_else(|| RpcError::new(INTERNAL_ERROR, "task vanished"))?;
            Ok(json!({ "task": task }))
        }
        "GetTask" => {
            let id = task_id_of(&params)?;
            let history = params
                .get("historyLength")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            let task = app
                .core
                .get(&id, history)
                .ok_or_else(|| RpcError::new(TASK_NOT_FOUND, "task not found"))?;
            Ok(serde_json::to_value(task).unwrap_or_default())
        }
        "ListTasks" => {
            let state = match params.get("status") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    serde_json::from_value::<TaskState>(v.clone())
                        .map_err(|_| RpcError::new(INVALID_PARAMS, "unknown status"))?,
                ),
            };
            let page_size = match params.get("pageSize").and_then(Value::as_u64) {
                None => 50,
                Some(n @ 1..=100) => n as usize,
                Some(_) => {
                    return Err(RpcError::new(INVALID_PARAMS, "pageSize must be 1 to 100"));
                }
            };
            let (tasks, token, total) = app.core.list(
                params.get("contextId").and_then(Value::as_str),
                state,
                page_size,
                params
                    .get("pageToken")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            )?;
            Ok(json!({
                "tasks": tasks,
                "nextPageToken": token,
                "pageSize": page_size,
                "totalSize": total,
            }))
        }
        "CancelTask" => {
            let id = task_id_of(&params)?;
            let task = app.core.cancel(&id).await?;
            Ok(serde_json::to_value(task).unwrap_or_default())
        }
        "CreateTaskPushNotificationConfig"
        | "GetTaskPushNotificationConfig"
        | "ListTaskPushNotificationConfigs"
        | "DeleteTaskPushNotificationConfig" => Err(RpcError::new(
            PUSH_NOT_SUPPORTED,
            "push notifications are not supported",
        )),
        "GetExtendedAgentCard" => Err(RpcError::new(
            UNSUPPORTED_OPERATION,
            "this agent has no extended card",
        )),
        _ => Err(RpcError::new(
            METHOD_NOT_FOUND,
            format!("unknown method {method}"),
        )),
    }
}

async fn start(
    app: &App,
    params: &Value,
) -> Result<(String, broadcast::Receiver<StreamResponse>), RpcError> {
    let message = params
        .get("message")
        .cloned()
        .ok_or_else(|| RpcError::new(INVALID_PARAMS, "params.message is required"))?;
    let message: Message = serde_json::from_value(message)
        .map_err(|e| RpcError::new(INVALID_PARAMS, format!("invalid message: {e}")))?;
    app.core.send(message).await
}

fn task_id_of(params: &Value) -> Result<String, RpcError> {
    params
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| RpcError::new(INVALID_PARAMS, "params.id is required"))
}

fn reply(id: &Value, result: Result<Value, RpcError>) -> Response {
    let body = match result {
        Ok(v) => rpc_result(id, v),
        Err(e) => rpc_error(id, &e),
    };
    axum::Json(body).into_response()
}

/// Stream a task's events as SSE, each wrapped in a JSON-RPC result, ending after the first
/// terminal status (or when the task waits on the caller, as the caller must send again).
fn sse(
    core: Arc<Core>,
    id: Value,
    task_id: String,
    first: Option<Task>,
    rx: broadcast::Receiver<StreamResponse>,
) -> Response {
    let events = events(core, id, task_id, first, rx);
    Sse::new(events).into_response()
}

fn events(
    core: Arc<Core>,
    id: Value,
    task_id: String,
    first: Option<Task>,
    rx: broadcast::Receiver<StreamResponse>,
) -> impl Stream<Item = Result<Event, Infallible>> {
    let initial = first.map(StreamResponse::task);
    stream::unfold((rx, initial, false), move |(mut rx, mut initial, done)| {
        let core = core.clone();
        let id = id.clone();
        let task_id = task_id.clone();
        async move {
            if done {
                return None;
            }
            let item = match initial.take() {
                Some(item) => item,
                None => loop {
                    match rx.recv().await {
                        Ok(item) => break item,
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            if let Some(t) = core.get(&task_id, None) {
                                break StreamResponse::task(t);
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                },
            };
            let last = item
                .status_update
                .as_ref()
                .is_some_and(|s| s.status.state.is_settled())
                || item
                    .task
                    .as_ref()
                    .is_some_and(|t| t.status.state.is_settled());
            let data = rpc_result(&id, serde_json::to_value(&item).unwrap_or_default());
            let event = Event::default().data(data.to_string());
            Some((Ok(event), (rx, initial, last)))
        }
    })
    .boxed()
}
