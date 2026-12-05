//! `a2a_list_agents` and `a2a_send_message`: call other A2A agents from a turn.

use agent_client_protocol::schema::v1::{ToolCallLocation, ToolKind};
use anyhow::Result;
use async_trait::async_trait;
use ed_acp::{function_def, DescribeCtx, ToolCtx, ToolOutcome, Toolset};
use serde_json::{json, Value};

use crate::client::{A2aClient, A2aPeer};
use a2a::{Part, PartContent, Task, TaskState};

const LIST: &str = "a2a_list_agents";
const SEND: &str = "a2a_send_message";

pub struct A2aTools {
    peers: Vec<A2aClient>,
}

impl A2aTools {
    pub fn new(peers: Vec<A2aPeer>) -> Self {
        Self {
            peers: peers.into_iter().map(A2aClient::new).collect(),
        }
    }

    /// Peers from `<PREFIX>_A2A_PEERS`: `name=card-url,name2=card-url2`, or a JSON array of
    /// `{name, cardUrl, token}`. `None` when the variable is unset or empty.
    pub fn from_env(env: &ed_acp::LlmEnv) -> Option<Self> {
        let raw = std::env::var(env.var("A2A_PEERS")).ok()?;
        let peers = parse_peers(&raw);
        (!peers.is_empty()).then(|| Self::new(peers))
    }

    fn peer(&self, name: &str) -> Option<&A2aClient> {
        self.peers.iter().find(|c| c.peer().name == name)
    }

    fn names(&self) -> Vec<&str> {
        self.peers.iter().map(|c| c.peer().name.as_str()).collect()
    }
}

pub fn parse_peers(raw: &str) -> Vec<A2aPeer> {
    let raw = raw.trim();
    if raw.starts_with('[') {
        let list: Vec<Value> = serde_json::from_str(raw).unwrap_or_default();
        return list
            .iter()
            .filter_map(|p| {
                Some(A2aPeer {
                    name: p["name"].as_str()?.to_string(),
                    card_url: p["cardUrl"].as_str()?.to_string(),
                    token: p["token"].as_str().map(str::to_string),
                })
            })
            .collect();
    }
    raw.split(',')
        .filter_map(|pair| {
            let (name, url) = pair.split_once('=')?;
            let (name, url) = (name.trim(), url.trim());
            (!name.is_empty() && !url.is_empty()).then(|| A2aPeer {
                name: name.to_string(),
                card_url: url.to_string(),
                token: None,
            })
        })
        .collect()
}

/// What the model reads of one part: its text, or its structured data as JSON.
fn part_text(part: &Part) -> Option<String> {
    match &part.content {
        PartContent::Text(text) => Some(text.clone()),
        PartContent::Data(data) => Some(data.to_string()),
        _ => None,
    }
}

fn summarize(task: &Task) -> String {
    let mut out = format!(
        "taskId: {}\ncontextId: {}\nstate: {:?}\n",
        task.id, task.context_id, task.status.state
    );
    let mut reply: Vec<String> = task
        .artifacts
        .iter()
        .flatten()
        .flat_map(|a| a.parts.iter().filter_map(part_text))
        .collect();
    if reply.is_empty() {
        if let Some(m) = &task.status.message {
            reply = m.parts.iter().filter_map(part_text).collect();
        }
    }
    if !reply.is_empty() {
        out.push_str(&format!("\n{}", reply.join("\n")));
    }
    if task.status.state == TaskState::InputRequired {
        out.push_str(
            "\n\nThe agent is waiting for an answer. Call a2a_send_message again with the same taskId and contextId.",
        );
    }
    out
}

#[async_trait]
impl Toolset for A2aTools {
    fn definitions(&self) -> Vec<Value> {
        vec![
            function_def(
                LIST,
                "List the other agents you can message over A2A, with what each one can do.",
                json!({ "type": "object", "properties": {} }),
            ),
            function_def(
                SEND,
                "Send a message to another agent over A2A and wait for its answer. To continue \
                 a conversation, pass the contextId from the last answer. To answer an agent that \
                 is waiting for input, also pass its taskId.",
                json!({
                    "type": "object",
                    "properties": {
                        "agent": { "type": "string", "enum": self.names(), "description": "The agent's name." },
                        "text": { "type": "string", "description": "What to say to it." },
                        "context_id": { "type": "string" },
                        "task_id": { "type": "string" }
                    },
                    "required": ["agent", "text"]
                }),
            ),
        ]
    }

    fn handles(&self, name: &str) -> bool {
        name == LIST || name == SEND
    }

    fn describe(
        &self,
        name: &str,
        args: &Value,
        _ctx: &DescribeCtx<'_>,
    ) -> (String, ToolKind, Vec<ToolCallLocation>) {
        let title = match name {
            LIST => "List A2A agents".to_string(),
            _ => format!("Message {}", args["agent"].as_str().unwrap_or("an agent")),
        };
        (title, ToolKind::Other, Vec::new())
    }

    async fn execute(
        &self,
        ctx: &ToolCtx,
        tool_call_id: &str,
        name: &str,
        args: Value,
    ) -> Result<ToolOutcome> {
        if name == LIST {
            let mut lines = Vec::new();
            for c in &self.peers {
                match c.card().await {
                    Ok(card) => {
                        let skills: Vec<String> = card
                            .skills
                            .iter()
                            .map(|s| format!("{}: {}", s.name, s.description))
                            .collect();
                        lines.push(format!(
                            "{} ({}): {}\n  skills: {}",
                            c.peer().name,
                            card.name,
                            card.description,
                            skills.join("; ")
                        ));
                    }
                    Err(e) => lines.push(format!("{}: unreachable ({e})", c.peer().name)),
                }
            }
            return Ok(ToolOutcome::ok(lines.join("\n")));
        }

        let agent = args["agent"].as_str().unwrap_or_default();
        let Some(client) = self.peer(agent) else {
            return Ok(ToolOutcome::err(format!(
                "Unknown agent {agent:?}. Known: {}.",
                self.names().join(", ")
            )));
        };
        let Some(text) = args["text"].as_str() else {
            return Ok(ToolOutcome::err("text is required"));
        };
        if !ctx.permit(tool_call_id, name, Vec::new()).await? {
            return Ok(ToolOutcome::err("The user declined to message that agent."));
        }
        let context_id = args["context_id"].as_str();
        let task_id = args["task_id"].as_str();
        let send = client.send(text, context_id, task_id, |_| {});
        let task = tokio::select! {
            () = ctx.cancel.cancelled() => {
                // Best effort: tell the peer to stop, and report what we know.
                if let Some(t) = task_id {
                    let _ = client.cancel(t).await;
                }
                return Ok(ToolOutcome::err("Cancelled."));
            }
            r = send => r,
        };
        Ok(match task {
            Ok(t) if matches!(t.status.state, TaskState::Failed | TaskState::Rejected) => {
                ToolOutcome::err(summarize(&t))
            }
            Ok(t) => ToolOutcome::ok(summarize(&t)),
            Err(e) => ToolOutcome::err(format!("A2A call failed: {e}")),
        })
    }
}
