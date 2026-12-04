//! A client for other A2A agents (JSON-RPC binding).

use futures::StreamExt;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::server::A2A_VERSION;
use crate::types::*;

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
        artifacts: Vec::new(),
        history: Vec::new(),
        metadata: None,
    }
}

/// Take the next complete SSE event off `buf` and return its data. Lines may end in LF or CRLF,
/// and a chunk may stop anywhere, so bytes are decoded only once an event is whole.
fn next_event(buf: &mut Vec<u8>) -> Option<String> {
    let mut start = 0;
    let mut data = Vec::new();
    while let Some(len) = buf[start..].iter().position(|&b| b == b'\n') {
        let line = &buf[start..start + len];
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        start += len + 1;
        if line.is_empty() {
            buf.drain(..start);
            return Some(data.join("\n"));
        }
        if let Some(rest) = String::from_utf8_lossy(line).strip_prefix("data:") {
            data.push(rest.trim_start().to_string());
        }
    }
    None
}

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

    /// The token, and `A2A-Version`: a 1.0 server reads a request without it as 0.3.
    fn authed(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let rb = rb.header("A2A-Version", A2A_VERSION);
        match &self.peer.token {
            Some(t) => rb.bearer_auth(t),
            None => rb,
        }
    }

    pub async fn card(&self) -> Result<AgentCard, String> {
        let resp = self
            .authed(self.http.get(&self.peer.card_url))
            .send()
            .await
            .map_err(|e| format!("cannot reach {}: {e}", self.peer.card_url))?;
        if !resp.status().is_success() {
            return Err(format!("{} answered {}", self.peer.card_url, resp.status()));
        }
        resp.json()
            .await
            .map_err(|e| format!("bad Agent Card: {e}"))
    }

    /// The JSON-RPC endpoint: the first `JSONRPC` interface, preferred order.
    async fn endpoint(&self) -> Result<String, String> {
        let card = self.card().await?;
        card.supported_interfaces
            .into_iter()
            .find(|i| i.protocol_binding.eq_ignore_ascii_case("JSONRPC"))
            .map(|i| i.url)
            .ok_or_else(|| "the agent offers no JSON-RPC interface".to_string())
    }

    fn message(text: &str, context_id: Option<&str>, task_id: Option<&str>) -> Value {
        let mut message = json!({
            "messageId": Uuid::new_v4().to_string(),
            "role": "ROLE_USER",
            "parts": [{ "text": text }],
        });
        if let Some(id) = context_id {
            message["contextId"] = json!(id);
        }
        if let Some(id) = task_id {
            message["taskId"] = json!(id);
        }
        message
    }

    async fn call(&self, url: &str, method: &str, params: Value) -> Result<Value, String> {
        let body = json!({ "jsonrpc": "2.0", "id": Uuid::new_v4().to_string(), "method": method, "params": params });
        let resp = self
            .authed(self.http.post(url).json(&body))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("{method}: HTTP {}", resp.status()));
        }
        let v: Value = resp.json().await.map_err(|e| e.to_string())?;
        if let Some(e) = v.get("error") {
            return Err(format!(
                "{method}: {} ({})",
                e["message"].as_str().unwrap_or("error"),
                e["code"]
            ));
        }
        Ok(v["result"].clone())
    }

    /// Send a message and wait until the task finishes or needs input.
    pub async fn send_message(
        &self,
        text: &str,
        context_id: Option<&str>,
        task_id: Option<&str>,
    ) -> Result<Task, String> {
        let url = self.endpoint().await?;
        let result = self
            .call(
                &url,
                "SendMessage",
                json!({ "message": Self::message(text, context_id, task_id) }),
            )
            .await?;
        let answer: StreamResponse =
            serde_json::from_value(result).map_err(|e| format!("bad answer: {e}"))?;
        match (answer.task, answer.message) {
            (Some(task), _) => Ok(task),
            (None, Some(message)) => Ok(task_of(message)),
            (None, None) => Err("the agent answered with neither a task nor a message".into()),
        }
    }

    /// Like [`send_message`](Self::send_message) over SSE; `on_status` sees each status line.
    pub async fn send_streaming(
        &self,
        text: &str,
        context_id: Option<&str>,
        task_id: Option<&str>,
        mut on_status: impl FnMut(&str) + Send,
    ) -> Result<Task, String> {
        let url = self.endpoint().await?;
        let body = json!({
            "jsonrpc": "2.0", "id": Uuid::new_v4().to_string(), "method": "SendStreamingMessage",
            "params": { "message": Self::message(text, context_id, task_id) },
        });
        let resp = self
            .authed(self.http.post(&url).json(&body))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let is_sse = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        if !resp.status().is_success() || !is_sse {
            let v: Value = resp.json().await.map_err(|e| e.to_string())?;
            return Err(v["error"]["message"]
                .as_str()
                .unwrap_or("the agent did not stream")
                .to_string());
        }
        let mut task_id = None;
        let mut buf = Vec::new();
        let mut bytes = resp.bytes_stream();
        while let Some(chunk) = bytes.next().await {
            buf.extend_from_slice(&chunk.map_err(|e| e.to_string())?);
            while let Some(data) = next_event(&mut buf) {
                let Ok(v) = serde_json::from_str::<Value>(&data) else {
                    continue;
                };
                if let Some(e) = v.get("error") {
                    return Err(e["message"].as_str().unwrap_or("error").to_string());
                }
                let Ok(ev) = serde_json::from_value::<StreamResponse>(v["result"].clone()) else {
                    continue;
                };
                // A message-only answer is the whole reply.
                if let Some(m) = ev.message {
                    return Ok(task_of(m));
                }
                if let Some(t) = &ev.task {
                    task_id = Some(t.id.clone());
                }
                if let Some(s) = &ev.status_update {
                    task_id = Some(s.task_id.clone());
                    if let Some(m) = &s.status.message {
                        on_status(&m.text());
                    }
                }
            }
        }
        let id = task_id.ok_or("the stream carried no task")?;
        self.get_task(&id).await
    }

    pub async fn get_task(&self, task_id: &str) -> Result<Task, String> {
        let url = self.endpoint().await?;
        let v = self.call(&url, "GetTask", json!({ "id": task_id })).await?;
        serde_json::from_value(v).map_err(|e| format!("bad task: {e}"))
    }

    pub async fn cancel_task(&self, task_id: &str) -> Result<Task, String> {
        let url = self.endpoint().await?;
        let v = self
            .call(&url, "CancelTask", json!({ "id": task_id }))
            .await?;
        serde_json::from_value(v).map_err(|e| format!("bad task: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::next_event;

    #[test]
    fn events_end_on_lf_or_crlf_and_survive_split_chunks() {
        let mut buf = b"data: {\"a\":1}\r\n\r\ndata: two\n\ndata: thr".to_vec();
        assert_eq!(next_event(&mut buf).as_deref(), Some("{\"a\":1}"));
        assert_eq!(next_event(&mut buf).as_deref(), Some("two"));
        assert_eq!(next_event(&mut buf), None);
        buf.extend_from_slice(b"ee\r\n\r\n");
        assert_eq!(next_event(&mut buf).as_deref(), Some("three"));
    }
}
