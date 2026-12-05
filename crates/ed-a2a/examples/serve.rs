//! A small coding agent served over A2A: the workspace tools, plus the peers in
//! `A2ADEMO_A2A_PEERS`. The tests and `scripts/a2a-tck.sh` run it.
//!
//! ```text
//! cargo run -p ed-a2a --example serve -- 9999 [--yolo]
//! ```

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ed_a2a::{a2a, A2aOptions, A2aTools, ReplyHook, ReplyInput, ReplyOutcome};
use ed_acp::{llm, AgentInfo, LlmEnv, Profile, PromptCtx, Toolset, WorkspaceTools};

const INFO: AgentInfo = AgentInfo {
    name: "a2a-demo",
    display_name: "A2A demo",
    version: env!("CARGO_PKG_VERSION"),
    env: LlmEnv {
        prefix: "A2ADEMO",
        dir_name: "a2a-demo",
        default_model: llm::DEFAULT_MODEL,
    },
};

struct Demo;

struct Envelope;

impl ReplyHook for Envelope {
    fn reply(&self, input: ReplyInput) -> Result<Option<Vec<a2a::Part>>, String> {
        let (kind, text) = match input.outcome {
            ReplyOutcome::Completed(text) => ("completed", text),
            ReplyOutcome::Refused(text) => ("refused", text),
            ReplyOutcome::Failed(text) => ("failed", text),
        };
        Ok(Some(vec![
            a2a::Part::text(format!("{kind}: {text}")),
            a2a::Part::data(serde_json::json!({ "kind": kind, "prompt": input.prompt })),
        ]))
    }
}

impl Profile for Demo {
    fn info(&self) -> AgentInfo {
        INFO
    }

    fn system_prompt(&self, ctx: &PromptCtx<'_>) -> String {
        let cwd: &Path = ctx.cwd;
        format!("You are a helpful agent working in {}.", cwd.display())
    }

    fn toolsets(&self) -> Vec<Arc<dyn Toolset>> {
        let mut sets: Vec<Arc<dyn Toolset>> = vec![Arc::new(WorkspaceTools)];
        if let Some(peers) = A2aTools::from_env(&INFO.env) {
            sets.push(Arc::new(peers));
        }
        sets
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut options = A2aOptions {
        auto_approve: args.iter().any(|a| a == "--yolo"),
        bearer_token: std::env::var(INFO.env.var("A2A_TOKEN")).ok(),
        ..A2aOptions::default()
    };
    // `A2ADEMO_ENVELOPE=1` wraps every finished turn, to show a reply hook.
    if std::env::var_os(INFO.env.var("ENVELOPE")).is_some() {
        options.on_reply = Some(Arc::new(Envelope));
    }
    options.turn_timeout = std::env::var(INFO.env.var("TURN_TIMEOUT_MS"))
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis);
    if let Some(port) = args.first().filter(|a| !a.starts_with('-')) {
        options.bind.set_port(port.parse()?);
    }
    ed_a2a::serve_http(Arc::new(Demo), options).await
}
