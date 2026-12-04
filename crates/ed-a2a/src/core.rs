//! Tasks: the in-memory store, and the driver that runs one agent turn per A2A task.
//!
//! One A2A `contextId` is one ACP session. One A2A task is one `session/prompt` turn. A tool
//! approval request from the agent parks the task in `TASK_STATE_INPUT_REQUIRED` until the
//! caller answers on the same `taskId`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::v1::{RequestPermissionOutcome, StopReason, ToolCallStatus};
use ed_acp::Profile;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, oneshot};
use uuid::Uuid;

use crate::bridge::{selected, Bridge, BridgeEvent};
use crate::types::*;

const REPLY_ARTIFACT: &str = "reply";

struct Pending {
    options: Vec<(String, String)>,
    answer: oneshot::Sender<RequestPermissionOutcome>,
}

struct Record {
    task: Task,
    session: String,
    events: broadcast::Sender<StreamResponse>,
    permission: Option<Pending>,
    cancel_requested: bool,
    reply: String,
    /// Orders `ListTasks`: bumped on every status change.
    seq: u64,
}

#[derive(Default)]
struct Store {
    tasks: HashMap<String, Record>,
    /// `contextId` to ACP session.
    contexts: HashMap<String, String>,
    seq: u64,
}

pub struct Core {
    bridge: Bridge,
    store: Mutex<Store>,
}

pub struct Settings {
    pub auto_approve: bool,
    pub workdir: PathBuf,
}

impl Core {
    pub async fn start(profile: Arc<dyn Profile>, settings: Settings) -> Result<Arc<Self>, String> {
        let bridge = Bridge::start(profile, settings.auto_approve, settings.workdir).await?;
        Ok(Arc::new(Self {
            bridge,
            store: Mutex::new(Store::default()),
        }))
    }

    /// `SendMessage` and `SendStreamingMessage`: start (or continue) a task. The receiver is
    /// subscribed before anything runs, so it sees every event.
    pub async fn send(
        self: &Arc<Self>,
        message: Message,
    ) -> Result<(String, broadcast::Receiver<StreamResponse>), RpcError> {
        if message.parts.is_empty() || message.parts.iter().any(|p| p.content_fields() != 1) {
            return Err(RpcError::new(
                INVALID_PARAMS,
                "message.parts must hold at least one part, each with exactly one of text, raw, url or data",
            ));
        }
        if message.role != Role::User {
            return Err(RpcError::new(
                INVALID_PARAMS,
                "message.role must be ROLE_USER",
            ));
        }
        match message.task_id.clone() {
            Some(task_id) => self.resume(&task_id, &message),
            None => self.begin(message).await,
        }
    }

    async fn begin(
        self: &Arc<Self>,
        message: Message,
    ) -> Result<(String, broadcast::Receiver<StreamResponse>), RpcError> {
        let context_id = message
            .context_id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let known = self
            .store
            .lock()
            .unwrap()
            .contexts
            .get(&context_id)
            .cloned();
        let session = match known {
            Some(s) => s,
            None => {
                if message.context_id.is_some() {
                    return Err(RpcError::new(INVALID_PARAMS, "unknown contextId"));
                }
                self.bridge
                    .new_session()
                    .await
                    .map_err(|e| RpcError::new(INTERNAL_ERROR, e))?
            }
        };
        let task_id = Uuid::new_v4().to_string();
        let (events, rx) = broadcast::channel(1024);
        {
            let mut store = self.store.lock().unwrap();
            let busy = store
                .tasks
                .values()
                .any(|r| r.task.context_id == context_id && !r.task.status.state.is_terminal());
            if busy {
                return Err(RpcError::new(
                    UNSUPPORTED_OPERATION,
                    "this context already has a task in progress",
                ));
            }
            store.contexts.insert(context_id.clone(), session.clone());
            store.seq += 1;
            let seq = store.seq;
            let mut msg = message.clone();
            msg.context_id = Some(context_id.clone());
            msg.task_id = Some(task_id.clone());
            let task = Task {
                id: task_id.clone(),
                context_id: context_id.clone(),
                status: TaskStatus {
                    state: TaskState::Submitted,
                    message: None,
                    timestamp: Some(now()),
                },
                artifacts: Vec::new(),
                history: vec![msg],
                metadata: None,
            };
            let _ = events.send(StreamResponse::task(task.clone()));
            store.tasks.insert(
                task_id.clone(),
                Record {
                    task,
                    session: session.clone(),
                    events,
                    permission: None,
                    cancel_requested: false,
                    reply: String::new(),
                    seq,
                },
            );
        }
        let (tx, events_rx) = mpsc::unbounded_channel();
        self.bridge.route(&session, tx);
        let core = self.clone();
        let id = task_id.clone();
        tokio::spawn(async move { core.drive(id, session, message.text(), events_rx).await });
        Ok((task_id, rx))
    }

    fn resume(
        &self,
        task_id: &str,
        message: &Message,
    ) -> Result<(String, broadcast::Receiver<StreamResponse>), RpcError> {
        let mut store = self.store.lock().unwrap();
        let record = store
            .tasks
            .get_mut(task_id)
            .ok_or_else(|| RpcError::new(TASK_NOT_FOUND, "task not found"))?;
        if message
            .context_id
            .as_ref()
            .is_some_and(|c| *c != record.task.context_id)
        {
            return Err(RpcError::new(
                INVALID_PARAMS,
                "contextId does not match the task",
            ));
        }
        if record.task.status.state.is_terminal() {
            return Err(RpcError::new(
                UNSUPPORTED_OPERATION,
                "the task is finished; start a new one in the same contextId",
            ));
        }
        let Some(pending) = record.permission.take() else {
            return Err(RpcError::new(
                UNSUPPORTED_OPERATION,
                "the task is not waiting for input",
            ));
        };
        let Some(option) = answer_of(message, &pending.options) else {
            let hint = pending
                .options
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            record.permission = Some(pending);
            return Err(RpcError::new(
                INVALID_PARAMS,
                format!(
                    "answer with the text allow or reject, or a data part {{\"permission\": <one of {hint}>}}"
                ),
            ));
        };
        let rx = record.events.subscribe();
        let _ = pending.answer.send(selected(option));
        record.task.history.push(message.clone());
        Self::set_status(&mut store, task_id, TaskState::Working, None);
        Ok((task_id.to_string(), rx))
    }

    /// Run the turn and translate what the agent does into task updates.
    async fn drive(
        self: Arc<Self>,
        task_id: String,
        session: String,
        text: String,
        mut events: mpsc::UnboundedReceiver<BridgeEvent>,
    ) {
        {
            let mut store = self.store.lock().unwrap();
            Self::set_status(&mut store, &task_id, TaskState::Working, None);
        }
        let turn = self.bridge.prompt(&session, text);
        tokio::pin!(turn);
        let result = loop {
            tokio::select! {
                result = &mut turn => break result,
                Some(event) = events.recv() => self.on_event(&task_id, event),
            }
        };
        while let Ok(event) = events.try_recv() {
            self.on_event(&task_id, event);
        }
        self.bridge.unroute(&session);
        self.finish(&task_id, result);
    }

    fn on_event(&self, task_id: &str, event: BridgeEvent) {
        let mut store = self.store.lock().unwrap();
        match event {
            BridgeEvent::Text(chunk) => {
                let Some(r) = store.tasks.get_mut(task_id) else {
                    return;
                };
                let first = r.reply.is_empty();
                r.reply.push_str(&chunk);
                let _ = r
                    .events
                    .send(StreamResponse::artifact(TaskArtifactUpdateEvent {
                        task_id: task_id.to_string(),
                        context_id: r.task.context_id.clone(),
                        artifact: Artifact {
                            artifact_id: REPLY_ARTIFACT.into(),
                            parts: vec![Part::text(chunk)],
                            name: Some("Reply".into()),
                            description: None,
                            metadata: None,
                        },
                        append: !first,
                        last_chunk: false,
                        metadata: None,
                    }));
            }
            BridgeEvent::Tool { id, title, status } => {
                // One update per tool call starting, and one per failure.
                let failed = matches!(status, Some(ToolCallStatus::Failed));
                let Some(title) = title.filter(|_| status.is_none() || failed) else {
                    return;
                };
                let text = if failed {
                    format!("Tool failed: {title}")
                } else {
                    format!("Running: {title}")
                };
                let Some(ctx) = store.tasks.get(task_id).map(|r| r.task.context_id.clone()) else {
                    return;
                };
                let message = Message::agent(text, task_id, &ctx);
                let mut message = message;
                message.metadata = Some(json!({ "toolCallId": id }));
                Self::set_status(&mut store, task_id, TaskState::Working, Some(message));
            }
            BridgeEvent::Permission {
                title,
                options,
                answer,
            } => {
                let Some(r) = store.tasks.get_mut(task_id) else {
                    return;
                };
                if r.cancel_requested {
                    let _ = answer.send(RequestPermissionOutcome::Cancelled);
                    return;
                }
                let listed: Vec<Value> = options
                    .iter()
                    .map(|(id, name)| json!({ "optionId": id, "name": name }))
                    .collect();
                let mut message = Message::agent(
                    format!("Approval needed: {title}"),
                    task_id,
                    &r.task.context_id,
                );
                message.parts.push(Part::data(
                    json!({ "permission": { "title": title, "options": listed } }),
                ));
                r.permission = Some(Pending { options, answer });
                Self::set_status(&mut store, task_id, TaskState::InputRequired, Some(message));
            }
        }
    }

    fn finish(&self, task_id: &str, result: Result<StopReason, String>) {
        let mut store = self.store.lock().unwrap();
        let Some(r) = store.tasks.get_mut(task_id) else {
            return;
        };
        r.permission = None;
        let state = if r.cancel_requested {
            TaskState::Canceled
        } else {
            match &result {
                Ok(StopReason::Cancelled) => TaskState::Canceled,
                Ok(StopReason::Refusal) => TaskState::Rejected,
                Ok(_) => TaskState::Completed,
                Err(_) => TaskState::Failed,
            }
        };
        let context_id = r.task.context_id.clone();
        let reply = std::mem::take(&mut r.reply);
        let text = match (&result, reply.is_empty()) {
            (Err(e), _) => e.clone(),
            (_, false) => reply.clone(),
            (Ok(StopReason::Refusal), true) => "The model refused to answer.".into(),
            _ => String::new(),
        };
        if !reply.is_empty() {
            let artifact = Artifact {
                artifact_id: REPLY_ARTIFACT.into(),
                parts: vec![Part::text(reply)],
                name: Some("Reply".into()),
                description: None,
                metadata: None,
            };
            r.task.artifacts = vec![artifact.clone()];
            let _ = r
                .events
                .send(StreamResponse::artifact(TaskArtifactUpdateEvent {
                    task_id: task_id.to_string(),
                    context_id: context_id.clone(),
                    artifact: Artifact {
                        parts: vec![Part::text("")],
                        ..artifact
                    },
                    append: true,
                    last_chunk: true,
                    metadata: None,
                }));
        }
        let message = (!text.is_empty()).then(|| Message::agent(text, task_id, &context_id));
        if let Some(m) = &message {
            r.task.history.push(m.clone());
        }
        Self::set_status(&mut store, task_id, state, message);
    }

    fn set_status(store: &mut Store, task_id: &str, state: TaskState, message: Option<Message>) {
        store.seq += 1;
        let seq = store.seq;
        let Some(r) = store.tasks.get_mut(task_id) else {
            return;
        };
        r.seq = seq;
        r.task.status = TaskStatus {
            state,
            message,
            timestamp: Some(now()),
        };
        let _ = r.events.send(StreamResponse::status(TaskStatusUpdateEvent {
            task_id: task_id.to_string(),
            context_id: r.task.context_id.clone(),
            status: r.task.status.clone(),
            metadata: None,
        }));
    }

    /// Wait until the task is terminal or waiting on the caller, then return its snapshot.
    pub async fn settle(
        &self,
        task_id: &str,
        rx: broadcast::Receiver<StreamResponse>,
    ) -> Option<Task> {
        self.wait(task_id, rx, TaskState::is_settled).await
    }

    async fn wait(
        &self,
        task_id: &str,
        mut rx: broadcast::Receiver<StreamResponse>,
        done: fn(TaskState) -> bool,
    ) -> Option<Task> {
        loop {
            if let Some(t) = self.get(task_id, None) {
                if done(t.status.state) && rx.is_empty() {
                    return Some(t);
                }
            }
            match rx.recv().await {
                Ok(ev) => {
                    let settled = ev.status_update.is_some_and(|s| done(s.status.state));
                    if settled {
                        return self.get(task_id, None);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return self.get(task_id, None),
            }
        }
    }

    pub fn get(&self, task_id: &str, history_length: Option<usize>) -> Option<Task> {
        let store = self.store.lock().unwrap();
        let mut task = store.tasks.get(task_id)?.task.clone();
        if let Some(n) = history_length {
            let skip = task.history.len().saturating_sub(n);
            task.history.drain(..skip);
        }
        Some(task)
    }

    /// Tasks newest first, `page_size` at a time. The token is the offset of the next page, or
    /// empty on the last one.
    pub fn list(
        &self,
        context_id: Option<&str>,
        state: Option<TaskState>,
        page_size: usize,
        page_token: &str,
    ) -> Result<(Vec<Task>, String, usize), RpcError> {
        let offset = if page_token.is_empty() {
            0
        } else {
            page_token
                .parse::<usize>()
                .map_err(|_| RpcError::new(INVALID_PARAMS, "invalid pageToken"))?
        };
        let store = self.store.lock().unwrap();
        let mut all: Vec<&Record> = store
            .tasks
            .values()
            .filter(|r| context_id.is_none_or(|c| r.task.context_id == c))
            .filter(|r| state.is_none_or(|s| r.task.status.state == s))
            .collect();
        all.sort_by(|a, b| b.seq.cmp(&a.seq));
        let total = all.len();
        let page: Vec<Task> = all
            .into_iter()
            .skip(offset)
            .take(page_size)
            .map(|r| {
                let mut t = r.task.clone();
                t.history.clear();
                t
            })
            .collect();
        let next = offset + page.len();
        let token = if next < total {
            next.to_string()
        } else {
            String::new()
        };
        Ok((page, token, total))
    }

    /// A snapshot for a new subscriber, and its event stream.
    pub fn subscribe(
        &self,
        task_id: &str,
    ) -> Result<(Task, broadcast::Receiver<StreamResponse>), RpcError> {
        let store = self.store.lock().unwrap();
        let r = store
            .tasks
            .get(task_id)
            .ok_or_else(|| RpcError::new(TASK_NOT_FOUND, "task not found"))?;
        if r.task.status.state.is_terminal() {
            return Err(RpcError::new(
                UNSUPPORTED_OPERATION,
                "the task is finished and cannot be subscribed to",
            ));
        }
        Ok((r.task.clone(), r.events.subscribe()))
    }

    pub async fn cancel(&self, task_id: &str) -> Result<Task, RpcError> {
        let (rx, session) = {
            let mut store = self.store.lock().unwrap();
            let r = store
                .tasks
                .get_mut(task_id)
                .ok_or_else(|| RpcError::new(TASK_NOT_FOUND, "task not found"))?;
            if r.task.status.state.is_terminal() {
                return Err(RpcError::new(
                    TASK_NOT_CANCELABLE,
                    "the task is already finished",
                ));
            }
            r.cancel_requested = true;
            if let Some(p) = r.permission.take() {
                let _ = p.answer.send(RequestPermissionOutcome::Cancelled);
            }
            (r.events.subscribe(), r.session.clone())
        };
        self.bridge.cancel(&session);
        tokio::time::timeout(
            Duration::from_secs(15),
            self.wait(task_id, rx, TaskState::is_terminal),
        )
        .await
        .ok()
        .flatten()
        .or_else(|| self.get(task_id, None))
        .ok_or_else(|| RpcError::new(TASK_NOT_FOUND, "task not found"))
    }
}

/// The ACP option the caller chose: a `{"permission": id}` data part, or the words allow or
/// reject.
fn answer_of(message: &Message, options: &[(String, String)]) -> Option<String> {
    let has = |id: &str| options.iter().any(|(o, _)| o == id);
    for part in &message.parts {
        if let Some(id) = part
            .data
            .as_ref()
            .and_then(|d| d.get("permission"))
            .and_then(Value::as_str)
        {
            return has(id).then(|| id.to_string());
        }
    }
    let text = message.text().trim().to_lowercase();
    let id = match text.as_str() {
        "allow" | "approve" | "yes" | "ok" | "allow once" => "allow_once",
        "always allow" => "allow_always",
        "reject" | "deny" | "no" | "reject once" => "reject_once",
        "always reject" => "reject_always",
        _ => return None,
    };
    has(id).then(|| id.to_string())
}
