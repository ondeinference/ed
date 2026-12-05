//! Serving an agent over A2A, and calling a peer.

use std::sync::{Arc, Mutex};

use ed_a2a::a2a::Part;
use ed_a2a::{A2aClient, A2aOptions, ReplyHook, ReplyInput, ReplyOutcome};
use ed_acp::Profile;
use pyo3::prelude::*;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::agent::NativeAgent;
use crate::types::{PyA2aOptions, PyA2aPeer};
use crate::{runtime, wait, AgentError};

/// The Python `on_reply`: `(kind, prompt, text)` to `None` or `[("text" | "data", str)]`.
struct PyHook(Py<PyAny>);

impl ReplyHook for PyHook {
    fn reply(&self, input: ReplyInput) -> Result<Option<Vec<Part>>, String> {
        let (kind, text) = match input.outcome {
            ReplyOutcome::Completed(text) => ("completed", text),
            ReplyOutcome::Refused(text) => ("refused", text),
            ReplyOutcome::Failed(text) => ("failed", text),
        };
        let parts = Python::attach(|py| {
            self.0
                .call1(py, (kind, input.prompt, text))?
                .extract::<Option<Vec<(String, String)>>>(py)
        })
        .map_err(|e| e.to_string())?;
        let Some(parts) = parts else {
            return Ok(None);
        };
        parts
            .into_iter()
            .map(|(kind, value)| match kind.as_str() {
                "data" => serde_json::from_str(&value)
                    .map(Part::data)
                    .map_err(|e| e.to_string()),
                _ => Ok(Part::text(value)),
            })
            .collect::<Result<_, _>>()
            .map(Some)
    }
}

/// A running A2A server.
#[pyclass]
pub struct ServerHandle {
    url: String,
    task: Mutex<Option<JoinHandle<std::io::Result<()>>>>,
}

#[pymethods]
impl ServerHandle {
    /// Where the server listens. The card advertises `public_url` when one is set.
    #[getter]
    fn url(&self) -> &str {
        &self.url
    }

    /// Block until the server stops. Ctrl-C raises `KeyboardInterrupt` and stops it.
    fn wait(&self, py: Python<'_>) -> PyResult<()> {
        let Some(mut task) = self.task.lock().unwrap().take() else {
            return Ok(());
        };
        match wait(py, &mut task) {
            Ok(joined) => joined
                .map_err(|e| AgentError::new_err(e.to_string()))?
                .map_err(Into::into),
            Err(interrupted) => {
                task.abort();
                Err(interrupted)
            }
        }
    }

    /// Stop listening and drop open connections.
    fn stop(&self, py: Python<'_>) -> PyResult<()> {
        if let Some(task) = self.task.lock().unwrap().take() {
            task.abort();
            wait(py, async {
                let _ = task.await;
            })?;
        }
        Ok(())
    }
}

#[pyfunction]
#[pyo3(signature = (agent, options, on_reply=None))]
pub fn serve(
    py: Python<'_>,
    agent: &NativeAgent,
    options: PyA2aOptions,
    on_reply: Option<Py<PyAny>>,
) -> PyResult<ServerHandle> {
    let mut options = A2aOptions::try_from(options)?;
    options.on_reply = on_reply.map(|f| Arc::new(PyHook(f)) as Arc<dyn ReplyHook>);
    let profile: Arc<dyn Profile> = agent.profile.clone();
    let started = wait(py, async move {
        let listener = TcpListener::bind(options.bind)
            .await
            .map_err(|e| format!("cannot bind {}: {e}", options.bind))?;
        let url = format!(
            "http://{}",
            listener.local_addr().map_err(|e| e.to_string())?
        );
        options.public_url.get_or_insert_with(|| url.clone());
        let app = ed_a2a::router(profile, options)
            .await
            .map_err(|e| e.to_string())?;
        Ok::<_, String>((url, listener, app))
    })?;
    let (url, listener, app) = started.map_err(AgentError::new_err)?;
    let task = runtime()?.spawn(async move { axum::serve(listener, app).await });
    Ok(ServerHandle {
        url,
        task: Mutex::new(Some(task)),
    })
}

/// Send `text` to a peer and follow the task until it finishes or needs input. Returns the
/// task as JSON.
#[pyfunction]
#[pyo3(signature = (peer, text, context_id=None, task_id=None))]
pub fn send(
    py: Python<'_>,
    peer: PyA2aPeer,
    text: String,
    context_id: Option<String>,
    task_id: Option<String>,
) -> PyResult<String> {
    let peer = peer.into();
    wait(py, async move {
        let task = A2aClient::new(peer)
            .send(&text, context_id.as_deref(), task_id.as_deref(), |_| {})
            .await?;
        serde_json::to_string(&task).map_err(|e| e.to_string())
    })?
    .map_err(AgentError::new_err)
}
