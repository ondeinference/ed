//! Serve any [`ed_acp::Profile`] over the A2A (Agent2Agent) protocol, and call other A2A agents
//! from a tool.
//!
//! Server side: [`serve_http`] publishes an Agent Card at `/.well-known/agent-card.json` and a
//! JSON-RPC endpoint (`SendMessage`, `SendStreamingMessage`, `GetTask`, `ListTasks`,
//! `CancelTask`, `SubscribeToTask`). Each `contextId` is one ACP session and each task one turn.
//! A tool that needs approval parks the task in `TASK_STATE_INPUT_REQUIRED` until the caller
//! answers on the same `taskId`.
//!
//! Client side: [`A2aTools`] gives the model `a2a_list_agents` and `a2a_send_message`. Add it
//! to a profile's `toolsets()` when [`A2aTools::from_env`] finds peers.
//!
//! Not supported: push notifications, the gRPC and HTTP+JSON bindings, the extended card.

mod bridge;
mod client;
mod core;
mod server;
mod tools;
pub mod types;

pub use client::{A2aClient, A2aPeer};
pub use server::{router, serve_http, A2aOptions};
pub use tools::{parse_peers, A2aTools};
