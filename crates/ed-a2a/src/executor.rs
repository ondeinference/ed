//! The a2a-rs [`AgentExecutor`] over an `ed-acp` agent.
//!
//! One A2A `contextId` is one ACP session. A turn runs in its own task and reports into a
//! channel. When the agent asks for tool approval, the channel is parked, the SDK's stream ends
//! at `TASK_STATE_INPUT_REQUIRED`, and the caller's next message on the same task picks it up.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use a2a::{
    A2AError, Artifact, Message, Part, PartContent, Role, StreamResponse, Task,
    TaskArtifactUpdateEvent, TaskState, TaskStatus, TaskStatusUpdateEvent,
};
use a2a_server::{AgentExecutor, ExecutorContext};
use agent_client_protocol::schema::v1::{RequestPermissionOutcome, StopReason, ToolCallStatus};
use futures::stream::{self, BoxStream, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

use crate::bridge::{selected, Bridge, BridgeEvent};
use crate::reply::{ReplyHook, ReplyInput, ReplyOutcome};

const REPLY_ARTIFACT: &str = "reply";

type Events = mpsc::UnboundedSender<Result<StreamResponse, A2AError>>;

enum TurnEvent {
    Agent(BridgeEvent),
    Done(Result<StopReason, String>),
}

struct Approval {
    options: Vec<(String, String)>,
    title: String,
    answer: oneshot::Sender<RequestPermissionOutcome>,
}

/// A running turn, as seen by whoever is currently streaming it.
struct Turn {
    prompt: String,
    events: mpsc::UnboundedReceiver<TurnEvent>,
    reply: String,
    approval: Option<Approval>,
}

#[derive(Default)]
struct State {
    /// `contextId` to ACP session.
    sessions: HashMap<String, String>,
    /// Sessions with a turn in flight: ACP takes one prompt per session at a time.
    busy: HashSet<String>,
    /// Task id to its session, while its turn runs.
    live: HashMap<String, String>,
    /// Turns waiting on the caller.
    parked: HashMap<String, Turn>,
}

struct Shared {
    bridge: Bridge,
    state: Mutex<State>,
    on_reply: Option<Arc<dyn ReplyHook>>,
    turn_timeout: Option<Duration>,
}

#[derive(Clone)]
pub struct EdExecutor {
    shared: Arc<Shared>,
}

impl EdExecutor {
    pub fn new(
        bridge: Bridge,
        on_reply: Option<Arc<dyn ReplyHook>>,
        turn_timeout: Option<Duration>,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                bridge,
                state: Mutex::default(),
                on_reply,
                turn_timeout,
            }),
        }
    }
}

impl AgentExecutor for EdExecutor {
    fn execute(
        &self,
        ctx: ExecutorContext,
    ) -> BoxStream<'static, Result<StreamResponse, A2AError>> {
        let shared = self.shared.clone();
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            if let Err(error) = shared.run(ctx, &tx).await {
                let _ = tx.send(Err(error));
            }
        });
        stream_of(rx)
    }

    fn cancel(&self, ctx: ExecutorContext) -> BoxStream<'static, Result<StreamResponse, A2AError>> {
        let (parked, session) = {
            let mut state = self.shared.state.lock().unwrap();
            (
                state.parked.remove(&ctx.task_id),
                state.live.get(&ctx.task_id).cloned(),
            )
        };
        // Dropping the parked turn drops its approval, which the agent reads as cancelled.
        drop(parked);
        if let Some(session) = session {
            self.shared.bridge.cancel(&session);
        }
        let event = status(&ctx.task_id, &ctx.context_id, TaskState::Canceled, None);
        stream::once(async move { Ok(event) }).boxed()
    }
}

fn stream_of(
    rx: mpsc::UnboundedReceiver<Result<StreamResponse, A2AError>>,
) -> BoxStream<'static, Result<StreamResponse, A2AError>> {
    stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (e, rx)) }).boxed()
}

impl Shared {
    async fn run(self: &Arc<Self>, ctx: ExecutorContext, tx: &Events) -> Result<(), A2AError> {
        let message = ctx
            .message
            .clone()
            .ok_or_else(|| A2AError::invalid_params("a message is required"))?;
        let waiting = ctx
            .stored_task
            .as_ref()
            .is_some_and(|t| t.status.state == TaskState::InputRequired);
        let parked = self.state.lock().unwrap().parked.remove(&ctx.task_id);
        // The first event of a response is the task itself.
        let _ = tx.send(Ok(StreamResponse::Task(snapshot(&ctx, &message))));
        match parked {
            Some(turn) => self.resume(ctx, message, turn, tx).await,
            None if waiting => Err(A2AError::unsupported_operation(
                "this task is no longer waiting; start a new one in the same contextId",
            )),
            None => self.begin(ctx, message, tx).await,
        }
    }

    async fn begin(
        self: &Arc<Self>,
        ctx: ExecutorContext,
        message: Message,
        tx: &Events,
    ) -> Result<(), A2AError> {
        let known = self
            .state
            .lock()
            .unwrap()
            .sessions
            .get(&ctx.context_id)
            .cloned();
        let session = match known {
            Some(session) => session,
            None => match self.new_session().await {
                Ok(session) => session,
                // With a hook, an agent that cannot start still answers on its own terms.
                Err(error) if self.on_reply.is_some() => {
                    let prompt = text_of(&message);
                    self.finish(&ctx, prompt, String::new(), Err(error), tx)
                        .await;
                    return Ok(());
                }
                Err(error) => return Err(A2AError::internal(error)),
            },
        };
        let free = {
            let mut state = self.state.lock().unwrap();
            let free = state.busy.insert(session.clone());
            if free {
                state
                    .sessions
                    .insert(ctx.context_id.clone(), session.clone());
                state.live.insert(ctx.task_id.clone(), session.clone());
            }
            free
        };
        if !free {
            let why = "this context already has a task in progress";
            let _ = tx.send(Ok(status(
                &ctx.task_id,
                &ctx.context_id,
                TaskState::Rejected,
                Some(agent_message(&ctx, vec![Part::text(why)])),
            )));
            return Ok(());
        }
        let _ = tx.send(Ok(status(
            &ctx.task_id,
            &ctx.context_id,
            TaskState::Working,
            None,
        )));
        let prompt = text_of(&message);
        let turn = Turn {
            events: self.start_turn(ctx.task_id.clone(), session, prompt.clone()),
            prompt,
            reply: String::new(),
            approval: None,
        };
        self.stream(ctx, turn, tx).await;
        Ok(())
    }

    /// A new session within the turn's time limit: it waits on the model list.
    async fn new_session(&self) -> Result<String, String> {
        tokio::select! {
            session = self.bridge.new_session() => session,
            () = expiry(self.turn_timeout) => Err("the turn timed out".to_string()),
        }
    }

    async fn resume(
        self: &Arc<Self>,
        ctx: ExecutorContext,
        message: Message,
        mut turn: Turn,
        tx: &Events,
    ) -> Result<(), A2AError> {
        let Some(approval) = turn.approval.take() else {
            return Err(A2AError::internal("the task has nothing to approve"));
        };
        let Some(option) = answer_of(&message, &approval.options) else {
            // Ask again. Never guess an approval.
            let ids = approval
                .options
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let hint = format!(
                "Answer with the text allow or reject, or a data part {{\"permission\": <one of {ids}>}}."
            );
            let event = input_required(&ctx, &approval, Some(&hint));
            turn.approval = Some(approval);
            self.state
                .lock()
                .unwrap()
                .parked
                .insert(ctx.task_id.clone(), turn);
            let _ = tx.send(Ok(event));
            return Ok(());
        };
        let _ = tx.send(Ok(status(
            &ctx.task_id,
            &ctx.context_id,
            TaskState::Working,
            None,
        )));
        let _ = approval.answer.send(selected(option));
        self.stream(ctx, turn, tx).await;
        Ok(())
    }

    /// Prompt the session in the background. The turn outlives any one A2A response.
    fn start_turn(
        self: &Arc<Self>,
        task_id: String,
        session: String,
        text: String,
    ) -> mpsc::UnboundedReceiver<TurnEvent> {
        let (agent_tx, mut agent_rx) = mpsc::unbounded_channel();
        let (tx, rx) = mpsc::unbounded_channel();
        self.bridge.route(&session, agent_tx);
        let shared = self.clone();
        tokio::spawn(async move {
            let result = {
                let turn = shared.bridge.prompt(&session, text);
                tokio::pin!(turn);
                let deadline = expiry(shared.turn_timeout);
                tokio::pin!(deadline);
                loop {
                    tokio::select! {
                        result = &mut turn => break result,
                        // Not awaiting the turn again: a hung request must not hold the task.
                        () = &mut deadline => {
                            shared.bridge.cancel(&session);
                            // Drop a pending approval, which the agent reads as cancelled.
                            let parked = shared.state.lock().unwrap().parked.remove(&task_id);
                            drop(parked);
                            break Err("the turn timed out".to_string());
                        }
                        // A send fails once nobody streams this turn any more. Dropping the
                        // event then rejects any approval it carries.
                        Some(event) = agent_rx.recv() => { let _ = tx.send(TurnEvent::Agent(event)); }
                    }
                }
            };
            while let Ok(event) = agent_rx.try_recv() {
                let _ = tx.send(TurnEvent::Agent(event));
            }
            shared.bridge.unroute(&session);
            {
                let mut state = shared.state.lock().unwrap();
                state.busy.remove(&session);
                state.live.remove(&task_id);
            }
            let _ = tx.send(TurnEvent::Done(result));
        });
        rx
    }

    /// Translate the turn into task updates until it ends or needs the caller.
    async fn stream(&self, ctx: ExecutorContext, mut turn: Turn, tx: &Events) {
        while let Some(event) = turn.events.recv().await {
            // The SDK drops the stream when the task is canceled.
            if tx.is_closed() {
                return;
            }
            match event {
                TurnEvent::Agent(BridgeEvent::Text(chunk)) => {
                    let append = !turn.reply.is_empty();
                    turn.reply.push_str(&chunk);
                    // A hook has to see the whole reply before the caller does.
                    if self.on_reply.is_none() {
                        let _ = tx.send(Ok(artifact(&ctx, chunk, append, false)));
                    }
                }
                TurnEvent::Agent(BridgeEvent::Tool {
                    id,
                    title,
                    status: s,
                }) => {
                    // One update per tool call starting, and one per failure.
                    let failed = matches!(s, Some(ToolCallStatus::Failed));
                    let Some(title) = title.filter(|_| s.is_none() || failed) else {
                        continue;
                    };
                    let text = if failed {
                        format!("Tool failed: {title}")
                    } else {
                        format!("Running: {title}")
                    };
                    let mut message = agent_message(&ctx, vec![Part::text(text)]);
                    message.metadata =
                        Some(HashMap::from([("toolCallId".to_string(), Value::from(id))]));
                    let _ = tx.send(Ok(status(
                        &ctx.task_id,
                        &ctx.context_id,
                        TaskState::Working,
                        Some(message),
                    )));
                }
                TurnEvent::Agent(BridgeEvent::Permission {
                    title,
                    options,
                    answer,
                }) => {
                    let approval = Approval {
                        options,
                        title,
                        answer,
                    };
                    let event = input_required(&ctx, &approval, None);
                    turn.approval = Some(approval);
                    // Park before telling the caller, who may answer at once.
                    self.state
                        .lock()
                        .unwrap()
                        .parked
                        .insert(ctx.task_id.clone(), turn);
                    let _ = tx.send(Ok(event));
                    return;
                }
                TurnEvent::Done(result) => {
                    self.finish(&ctx, turn.prompt, turn.reply, result, tx).await;
                    return;
                }
            }
        }
    }

    /// Report how the turn ended, through the product's hook when there is one.
    async fn finish(
        &self,
        ctx: &ExecutorContext,
        prompt: String,
        reply: String,
        result: Result<StopReason, String>,
        tx: &Events,
    ) {
        let outcome = match &result {
            Ok(StopReason::Cancelled) => None,
            Ok(StopReason::Refusal) => Some(ReplyOutcome::Refused(reply.clone())),
            Ok(_) => Some(ReplyOutcome::Completed(reply.clone())),
            Err(e) => Some(ReplyOutcome::Failed(e.clone())),
        };
        if let (Some(hook), Some(outcome)) = (self.on_reply.clone(), outcome) {
            let input = ReplyInput { prompt, outcome };
            let replied = tokio::task::spawn_blocking(move || hook.reply(input))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);
            match replied {
                Ok(Some(parts)) => {
                    let _ = tx.send(Ok(artifact_of(ctx, parts, false, true)));
                    let state = TaskState::Completed;
                    let _ = tx.send(Ok(status(&ctx.task_id, &ctx.context_id, state, None)));
                    return;
                }
                Ok(None) => {}
                // A hook that failed has not approved the model's text for the caller.
                Err(e) => {
                    tracing::error!("the reply hook failed: {e}");
                    let message = agent_message(ctx, vec![Part::text("the reply hook failed")]);
                    let state = TaskState::Failed;
                    let _ = tx.send(Ok(status(
                        &ctx.task_id,
                        &ctx.context_id,
                        state,
                        Some(message),
                    )));
                    return;
                }
            }
        }
        report(ctx, reply, result, tx);
    }
}

/// Resolves after `limit`, or never without one.
async fn expiry(limit: Option<Duration>) {
    match limit {
        Some(limit) => tokio::time::sleep(limit).await,
        None => std::future::pending().await,
    }
}

fn report(ctx: &ExecutorContext, reply: String, result: Result<StopReason, String>, tx: &Events) {
    let state = match &result {
        Ok(StopReason::Cancelled) => TaskState::Canceled,
        Ok(StopReason::Refusal) => TaskState::Rejected,
        Ok(_) => TaskState::Completed,
        Err(_) => TaskState::Failed,
    };
    let text = match (&result, reply.is_empty()) {
        (Err(e), _) => e.clone(),
        (_, false) => reply.clone(),
        (Ok(StopReason::Refusal), true) => "The model refused to answer.".into(),
        _ => String::new(),
    };
    if !reply.is_empty() {
        // Replace the streamed chunks with the whole reply as one part.
        let _ = tx.send(Ok(artifact(ctx, reply, false, true)));
    }
    let message = (!text.is_empty()).then(|| agent_message(ctx, vec![Part::text(text)]));
    let _ = tx.send(Ok(status(&ctx.task_id, &ctx.context_id, state, message)));
}

/// The task as it stands when this message arrives.
fn snapshot(ctx: &ExecutorContext, message: &Message) -> Task {
    let mut task = ctx.stored_task.clone().unwrap_or_else(|| Task {
        id: ctx.task_id.clone(),
        context_id: ctx.context_id.clone(),
        status: TaskStatus {
            state: TaskState::Submitted,
            message: None,
            timestamp: None,
        },
        artifacts: None,
        history: None,
        metadata: None,
    });
    let asked = task.status.message.take();
    let history = task.history.get_or_insert_with(Vec::new);
    for seen in asked.iter().chain(std::iter::once(message)) {
        if history.iter().all(|m| m.message_id != seen.message_id) {
            history.push(seen.clone());
        }
    }
    task.status.state = TaskState::Working;
    task
}

fn status(
    task_id: &str,
    context_id: &str,
    state: TaskState,
    message: Option<Message>,
) -> StreamResponse {
    StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
        task_id: task_id.to_string(),
        context_id: context_id.to_string(),
        status: TaskStatus {
            state,
            message,
            // The SDK fills it in.
            timestamp: None,
        },
        metadata: None,
    })
}

fn artifact(ctx: &ExecutorContext, text: String, append: bool, last: bool) -> StreamResponse {
    artifact_of(ctx, vec![Part::text(text)], append, last)
}

fn artifact_of(
    ctx: &ExecutorContext,
    parts: Vec<Part>,
    append: bool,
    last: bool,
) -> StreamResponse {
    StreamResponse::ArtifactUpdate(TaskArtifactUpdateEvent {
        task_id: ctx.task_id.clone(),
        context_id: ctx.context_id.clone(),
        artifact: Artifact {
            artifact_id: REPLY_ARTIFACT.into(),
            name: Some("Reply".into()),
            description: None,
            parts,
            metadata: None,
            extensions: None,
        },
        append: Some(append),
        last_chunk: Some(last),
        metadata: None,
    })
}

fn agent_message(ctx: &ExecutorContext, parts: Vec<Part>) -> Message {
    let mut message = Message::new(Role::Agent, parts);
    message.task_id = Some(ctx.task_id.clone());
    message.context_id = Some(ctx.context_id.clone());
    message
}

fn input_required(
    ctx: &ExecutorContext,
    approval: &Approval,
    hint: Option<&str>,
) -> StreamResponse {
    let options: Vec<Value> = approval
        .options
        .iter()
        .map(|(id, name)| json!({ "optionId": id, "name": name }))
        .collect();
    let mut text = format!("Approval needed: {}", approval.title);
    if let Some(hint) = hint {
        text.push('\n');
        text.push_str(hint);
    }
    let data = json!({ "permission": { "title": approval.title, "options": options } });
    let message = agent_message(ctx, vec![Part::text(text), Part::data(data)]);
    status(
        &ctx.task_id,
        &ctx.context_id,
        TaskState::InputRequired,
        Some(message),
    )
}

/// The message's text parts joined with newlines.
fn text_of(message: &Message) -> String {
    message
        .parts
        .iter()
        .filter_map(Part::as_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The ACP option the caller chose: a `{"permission": id}` data part, or the words allow or
/// reject.
fn answer_of(message: &Message, options: &[(String, String)]) -> Option<String> {
    let has = |id: &str| options.iter().any(|(o, _)| o == id);
    for part in &message.parts {
        if let PartContent::Data(data) = &part.content {
            if let Some(id) = data.get("permission").and_then(Value::as_str) {
                return has(id).then(|| id.to_string());
            }
        }
    }
    let id = match text_of(message).trim().to_lowercase().as_str() {
        "allow" | "approve" | "yes" | "ok" | "allow once" => "allow_once",
        "always allow" => "allow_always",
        "reject" | "deny" | "no" | "reject once" => "reject_once",
        "always reject" => "reject_always",
        _ => return None,
    };
    has(id).then(|| id.to_string())
}
