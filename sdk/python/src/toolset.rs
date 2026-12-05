//! Python functions as an `ed-acp` [`Toolset`]. A mutating tool asks before it runs.

use ed_acp::agent_client_protocol::schema::v1::{ToolCallContent, ToolCallLocation, ToolKind};
use ed_acp::{function_def, truncate, DescribeCtx, ToolCtx, ToolOutcome, Toolset};
use pyo3::prelude::*;
use serde_json::Value;

/// One function: `invoke` takes the arguments as a JSON object and returns text.
pub struct PyTool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub mutating: bool,
    pub invoke: Py<PyAny>,
}

pub struct PyToolset(pub Vec<PyTool>);

impl PyToolset {
    fn find(&self, name: &str) -> Option<&PyTool> {
        self.0.iter().find(|t| t.name == name)
    }
}

#[async_trait::async_trait]
impl Toolset for PyToolset {
    fn definitions(&self) -> Vec<Value> {
        self.0
            .iter()
            .map(|t| function_def(&t.name, &t.description, t.parameters.clone()))
            .collect()
    }

    fn handles(&self, name: &str) -> bool {
        self.find(name).is_some()
    }

    fn describe(
        &self,
        name: &str,
        _args: &Value,
        _ctx: &DescribeCtx<'_>,
    ) -> (String, ToolKind, Vec<ToolCallLocation>) {
        let kind = match self.find(name) {
            Some(tool) if !tool.mutating => ToolKind::Read,
            _ => ToolKind::Execute,
        };
        (name.to_string(), kind, Vec::new())
    }

    async fn execute(
        &self,
        ctx: &ToolCtx,
        tool_call_id: &str,
        name: &str,
        args: Value,
    ) -> anyhow::Result<ToolOutcome> {
        let tool = self
            .find(name)
            .ok_or_else(|| anyhow::anyhow!("unknown tool {name}"))?;
        if tool.mutating {
            let shown = serde_json::to_string_pretty(&args)?;
            let preview = format!("Run `{name}` with:\n```json\n{}\n```", truncate(shown));
            let content = vec![ToolCallContent::from(preview)];
            if !ctx.permit(tool_call_id, name, content).await? {
                return Ok(ToolOutcome::err("The user rejected this tool call."));
            }
        }
        let invoke = Python::attach(|py| tool.invoke.clone_ref(py));
        let args = args.to_string();
        // Off the async threads: the function may block.
        let out = tokio::task::spawn_blocking(move || {
            Python::attach(|py| invoke.call1(py, (args,))?.extract::<String>(py))
        })
        .await??;
        Ok(ToolOutcome::ok(truncate(out)))
    }
}
