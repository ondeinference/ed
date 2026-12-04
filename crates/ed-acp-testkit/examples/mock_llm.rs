//! A scripted model for running an agent by hand or under an external test tool: answers every
//! request with `MOCK_REPLY` (default "ok") and prints its base URL on the first line.
//!
//! ```text
//! cargo run -p ed-acp-testkit --example mock_llm
//! ```

use std::sync::Arc;

use ed_acp_testkit::{MockStats, Script, Step, start_mock_llm};

#[tokio::main]
async fn main() {
    let reply: &'static str = Box::leak(
        std::env::var("MOCK_REPLY")
            .unwrap_or_else(|_| "ok".into())
            .into_boxed_str(),
    );
    let url = start_mock_llm(
        Script(vec![Step::Final(reply)]),
        Arc::new(MockStats::default()),
    )
    .await;
    println!("{url}");
    std::future::pending::<()>().await;
}
