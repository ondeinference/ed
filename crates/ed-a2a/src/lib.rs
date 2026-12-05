//! Serve any [`ed_acp::Profile`] over the A2A (Agent2Agent) protocol, and call other A2A agents
//! from a tool.
//!
//! The protocol itself is the official SDK, [a2a-rs](https://github.com/a2aproject/a2a-rs);
//! this crate is the adapter between its tasks and ACP sessions.
//!
//! Server side: [`serve_http`] publishes an Agent Card at `/.well-known/agent-card.json` and the
//! A2A 1.0 JSON-RPC endpoint. Each `contextId` is one ACP session and each task one turn. A tool
//! that needs approval parks the task in `TASK_STATE_INPUT_REQUIRED` until the caller answers on
//! the same `taskId`.
//!
//! Client side: [`A2aTools`] gives the model `a2a_list_agents` and `a2a_send_message`. Add it
//! to a profile's `toolsets()` when [`A2aTools::from_env`] finds peers.
//!
//! Not served: push notifications, the gRPC and HTTP+JSON bindings, the extended card.

mod bridge;
mod client;
mod executor;
mod reply;
mod server;
mod tools;
pub mod types;

/// The A2A wire types, as `a2a-lf` defines them.
pub use a2a;
pub use bridge::{Bridge, BridgeEvent};
pub use client::{A2aClient, A2aPeer};
pub use reply::{ReplyHook, ReplyInput, ReplyOutcome};
pub use server::{router, serve_http, A2aOptions};
pub use tools::{parse_peers, A2aTools};
