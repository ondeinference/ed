//! A small coding agent served over A2A: the workspace tools, plus the peers in
//! `A2ADEMO_A2A_PEERS`. The tests and `scripts/a2a-tck.sh` run it.
//!
//! ```text
//! cargo run -p ed-a2a --example serve -- 9999 [--yolo]
//! ```

use std::path::Path;
use std::sync::Arc;

use ed_a2a::{A2aOptions, A2aTools};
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
    if let Some(port) = args.first().filter(|a| !a.starts_with('-')) {
        options.bind.set_port(port.parse()?);
    }
    ed_a2a::serve_http(Arc::new(Demo), options).await
}
