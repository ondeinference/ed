# ed-a2a

Serve any [`ed-acp`](../ed-acp) agent over the [A2A](https://a2a-protocol.org) (Agent2Agent)
protocol, and let an agent message other A2A agents from a tool.

## Serve an agent

```rust
let profile = std::sync::Arc::new(MyProfile);
ed_a2a::serve_http(profile, ed_a2a::A2aOptions::default()).await?; // 127.0.0.1:9999
```

The Agent Card is at `/.well-known/agent-card.json`. The JSON-RPC endpoint at `/` handles
`SendMessage`, `SendStreamingMessage` (SSE), `GetTask`, `ListTasks`, `CancelTask` and
`SubscribeToTask`.

| A2A | ACP |
|---|---|
| `contextId` | one session |
| task | one `session/prompt` turn |
| agent reply text | the task's `reply` artifact, streamed as artifact updates |
| a tool call starting | `TASK_STATE_WORKING` status update |
| a tool needing approval | `TASK_STATE_INPUT_REQUIRED` until the caller answers |
| `refusal` stop reason | `TASK_STATE_REJECTED` |

Tool approval is never skipped. To approve, send a message on the same `taskId` with the text
`allow` or `reject`, or a data part `{"permission": "<optionId>"}`. `A2aOptions::auto_approve`
is the same switch as `--yolo` over ACP. Set `bearer_token` to require `Authorization: Bearer`.

## Call other agents

```rust
// in Profile::toolsets()
if let Some(peers) = ed_a2a::A2aTools::from_env(&INFO.env) {
    sets.push(Arc::new(peers));
}
```

`<PREFIX>_A2A_PEERS=name=<card url>,name2=<card url>` (or a JSON array of
`{name, cardUrl, token}`) gives the model `a2a_list_agents` and `a2a_send_message`. Sending is a
mutating tool, so it asks first.

## Not supported

Push notifications, the gRPC and HTTP+JSON bindings, the extended Agent Card, and task
persistence across restarts. The card declares none of them, and the calls return the A2A
"not supported" errors.

## Try it and test it

`cargo run -p ed-a2a --example serve -- 9999` serves a small agent with the workspace tools.
`cargo test -p ed-a2a` drives it against a scripted model, including one agent calling another.
`scripts/a2a-tck.sh` runs the official [a2a-tck](https://github.com/a2aproject/a2a-tck) against
it; it has not been run yet.
