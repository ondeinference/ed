//! An `ed-acp` [`Profile`] filled in from Python.

use std::sync::Arc;

use ed_acp::{AgentInfo, Profile, PromptCtx, Toolset};
use pyo3::prelude::*;

use crate::toolset::PyToolset;

pub struct PyProfile {
    pub info: AgentInfo,
    /// Called with `(cwd, surface)` every turn.
    pub system_prompt: Py<PyAny>,
    pub tools: Arc<PyToolset>,
}

#[async_trait::async_trait]
impl Profile for PyProfile {
    fn info(&self) -> AgentInfo {
        self.info
    }

    fn system_prompt(&self, ctx: &PromptCtx<'_>) -> String {
        self.try_system_prompt(ctx).unwrap_or_default()
    }

    // `ed-acp` calls this one, so a callback that raises fails the turn.
    fn try_system_prompt(&self, ctx: &PromptCtx<'_>) -> anyhow::Result<String> {
        let cwd = ctx.cwd.to_string_lossy().into_owned();
        Python::attach(|py| {
            self.system_prompt
                .call1(py, (cwd, ctx.surface))?
                .extract::<String>(py)
        })
        .map_err(|e| anyhow::anyhow!("system prompt: {e}"))
    }

    fn toolsets(&self) -> Vec<Arc<dyn Toolset>> {
        if self.tools.0.is_empty() {
            return Vec::new();
        }
        vec![self.tools.clone()]
    }
}
