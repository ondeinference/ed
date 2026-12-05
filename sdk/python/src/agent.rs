//! The agent object, and one-shot turns served in-process.

use std::path::PathBuf;
use std::sync::Arc;

use ed_a2a::{Bridge, BridgeEvent};
use ed_acp::agent_client_protocol::schema::v1::StopReason;
use ed_acp::{AgentInfo, Profile};
use pyo3::prelude::*;
use tokio::sync::mpsc;

use crate::profile::PyProfile;
use crate::toolset::{PyTool, PyToolset};
use crate::types::{absolute, duration, leak, PyLlmEnv};
use crate::{wait, AgentError};

/// `(name, description, parameters as JSON, mutating, invoke)`.
type ToolSpec = (String, String, String, bool, Py<PyAny>);

#[pyclass]
pub struct NativeAgent {
    pub profile: Arc<PyProfile>,
}

#[pymethods]
impl NativeAgent {
    #[new]
    fn new(
        name: String,
        display_name: String,
        version: String,
        env: PyLlmEnv,
        system_prompt: Py<PyAny>,
        tools: Vec<ToolSpec>,
    ) -> PyResult<Self> {
        let tools = tools
            .into_iter()
            .map(|(name, description, parameters, mutating, invoke)| {
                let parameters = serde_json::from_str(&parameters)
                    .map_err(|e| AgentError::new_err(format!("{name}: {e}")))?;
                Ok(PyTool {
                    name,
                    description,
                    parameters,
                    mutating,
                    invoke,
                })
            })
            .collect::<PyResult<Vec<_>>>()?;
        let info = AgentInfo {
            name: leak(name),
            display_name: leak(display_name),
            version: leak(version),
            env: env.into(),
        };
        Ok(Self {
            profile: Arc::new(PyProfile {
                info,
                system_prompt,
                tools: Arc::new(PyToolset(tools)),
            }),
        })
    }

    #[pyo3(signature = (prompt, workdir=None, auto_approve=false, timeout=None))]
    fn run(
        &self,
        py: Python<'_>,
        prompt: String,
        workdir: Option<PathBuf>,
        auto_approve: bool,
        timeout: Option<f64>,
    ) -> PyResult<String> {
        let profile: Arc<dyn Profile> = self.profile.clone();
        let workdir = absolute(workdir)?;
        let limit = duration(timeout)?;
        let turn = turn(profile, prompt, workdir, auto_approve);
        wait(py, async move {
            match limit {
                Some(limit) => tokio::time::timeout(limit, turn)
                    .await
                    .unwrap_or_else(|_| Err("the turn timed out".into())),
                None => turn.await,
            }
        })?
        .map_err(AgentError::new_err)
    }
}

/// One session, one prompt. A tool that needs approval is rejected unless `auto_approve`.
async fn turn(
    profile: Arc<dyn Profile>,
    prompt: String,
    workdir: PathBuf,
    auto_approve: bool,
) -> Result<String, String> {
    let bridge = Bridge::start(profile, auto_approve, workdir).await?;
    let session = bridge.new_session().await?;
    let (tx, mut rx) = mpsc::unbounded_channel();
    bridge.route(&session, tx);
    let mut reply = String::new();
    let result = {
        let prompted = bridge.prompt(&session, prompt);
        tokio::pin!(prompted);
        loop {
            tokio::select! {
                result = &mut prompted => break result,
                // Dropping a permission event rejects it.
                Some(event) = rx.recv() => collect(&mut reply, event),
            }
        }
    };
    while let Ok(event) = rx.try_recv() {
        collect(&mut reply, event);
    }
    match result? {
        StopReason::Refusal => Err("the model refused to answer".into()),
        StopReason::Cancelled => Err("the turn was cancelled".into()),
        _ => Ok(reply),
    }
}

fn collect(reply: &mut String, event: BridgeEvent) {
    if let BridgeEvent::Text(chunk) = event {
        reply.push_str(&chunk);
    }
}
