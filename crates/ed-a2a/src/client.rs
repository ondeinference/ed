//! A peer agent, reached with the a2a-rs client.

use std::sync::Arc;

use a2a::{
    AgentCard, CancelTaskRequest, GetTaskRequest, Message, Part, Role, SendMessageRequest,
    StreamResponse, Task, TaskState, TaskStatus,
};
use a2a_client::auth::AuthInterceptor;
use a2a_client::{A2AClient, A2AClientFactory, Transport};
use futures::StreamExt;

#[derive(Debug, Clone)]
pub struct A2aPeer {
    pub name: String,
    /// The peer's Agent Card URL, usually `<origin>/.well-known/agent-card.json`.
    pub card_url: String,
    pub token: Option<String>,
}

#[derive(Clone)]
pub struct A2aClient {
    http: reqwest::Client,
    peer: A2aPeer,
}

type Client = A2AClient<Box<dyn Transport>>;

impl A2aClient {
    pub fn new(peer: A2aPeer) -> Self {
        Self {
            http: reqwest::Client::new(),
            peer,
        }
    }

    pub fn peer(&self) -> &A2aPeer {
        &self.peer
    }

    /// The card at exactly the configured URL, which need not be the well-known path.
    pub async fn card(&self) -> Result<AgentCard, String> {
        let mut request = self.http.get(&self.peer.card_url);
        if let Some(token) = &self.peer.token {
            request = request.bearer_auth(token);
        }
        let response = request
            .send()
            .await
            .map_err(|e| format!("cannot reach {}: {e}", self.peer.card_url))?;
        if !response.status().is_success() {
            return Err(format!(
                "{} answered {}",
                self.peer.card_url,
                response.status()
            ));
        }
        response
            .json()
            .await
            .map_err(|e| format!("bad Agent Card: {e}"))
    }

    async fn connect(&self) -> Result<Client, String> {
        let card = self.card().await?;
        let mut factory = A2AClientFactory::builder();
        if let Some(token) = &self.peer.token {
            factory = factory.with_interceptor(Arc::new(AuthInterceptor::bearer(token.clone())));
        }
        factory
            .build()
            .create_from_card(&card)
            .await
            .map_err(|e| e.to_string())
    }

    /// Send a message and follow the stream until the task finishes or needs input. `on_status`
    /// sees each status line.
    pub async fn send(
        &self,
        text: &str,
        context_id: Option<&str>,
        task_id: Option<&str>,
        mut on_status: impl FnMut(&str) + Send,
    ) -> Result<Task, String> {
        let client = self.connect().await?;
        let mut message = Message::new(Role::User, vec![Part::text(text)]);
        message.context_id = context_id.map(str::to_string);
        message.task_id = task_id.map(str::to_string);
        let request = SendMessageRequest {
            message,
            configuration: None,
            metadata: None,
            tenant: None,
        };
        let mut events = client
            .send_streaming_message(&request)
            .await
            .map_err(|e| e.to_string())?;
        let mut task_id = None;
        while let Some(event) = events.next().await {
            match event.map_err(|e| e.to_string())? {
                // A message-only answer is the whole reply.
                StreamResponse::Message(message) => return Ok(task_of(message)),
                StreamResponse::Task(task) => task_id = Some(task.id),
                StreamResponse::StatusUpdate(update) => {
                    task_id = Some(update.task_id);
                    if let Some(message) = &update.status.message {
                        for line in message.parts.iter().filter_map(Part::as_text) {
                            on_status(line);
                        }
                    }
                }
                StreamResponse::ArtifactUpdate(update) => task_id = Some(update.task_id),
            }
        }
        let id = task_id.ok_or("the stream carried no task")?;
        client
            .get_task(&GetTaskRequest {
                id,
                history_length: None,
                tenant: None,
            })
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn cancel(&self, task_id: &str) -> Result<Task, String> {
        self.connect()
            .await?
            .cancel_task(&CancelTaskRequest {
                id: task_id.to_string(),
                metadata: None,
                tenant: None,
            })
            .await
            .map_err(|e| e.to_string())
    }
}

/// A direct message answer, shaped as a finished task with no task id.
fn task_of(message: Message) -> Task {
    Task {
        id: String::new(),
        context_id: message.context_id.clone().unwrap_or_default(),
        status: TaskStatus {
            state: TaskState::Completed,
            message: Some(message),
            timestamp: None,
        },
        artifacts: None,
        history: None,
        metadata: None,
    }
}
