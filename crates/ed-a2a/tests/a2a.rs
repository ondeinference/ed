//! The A2A server end to end: the `serve` example against a scripted model, including one agent
//! calling another.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ed_acp_testkit::{mock, temp_dir, Step, MODEL, TEST_KEY};
use serde_json::{json, Value};
use tokio::process::{Child, Command};

/// Cargo builds examples with the tests, next to the test binary's `deps` directory.
fn example() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let target = exe.parent().and_then(Path::parent).unwrap();
    target
        .join("examples")
        .join(format!("serve{}", std::env::consts::EXE_SUFFIX))
}

struct Server {
    base: String,
    http: reqwest::Client,
    _child: Child,
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Start the example agent on a free port with `extra` environment and wait for its card.
async fn serve(url: &str, work: &Path, extra: &[(&str, String)], yolo: bool) -> Server {
    let port = free_port();
    let home = temp_dir("a2a-home");
    let mut cmd = Command::new(example());
    cmd.arg(port.to_string())
        .env_clear()
        .env("HOME", &home)
        .env("PATH", &home)
        .env("A2ADEMO_DATA_DIR", temp_dir("a2a-data"))
        .env("A2ADEMO_BASE_URL", url)
        .env("A2ADEMO_MODEL", MODEL)
        .env("ONDE_API_KEY", TEST_KEY)
        .current_dir(work)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    // Windows needs these to open sockets and temporary files.
    for name in ["SystemRoot", "TEMP", "TMP"] {
        if let Ok(value) = std::env::var(name) {
            cmd.env(name, value);
        }
    }
    if yolo {
        cmd.arg("--yolo");
    }
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let child = cmd.spawn().expect("spawn the serve example");
    let base = format!("http://127.0.0.1:{port}");
    let http = reqwest::Client::new();
    for _ in 0..100 {
        if http
            .get(format!("{base}/.well-known/agent-card.json"))
            .send()
            .await
            .is_ok()
        {
            return Server {
                base,
                http,
                _child: child,
            };
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the serve example did not start");
}

impl Server {
    async fn rpc(&self, method: &str, params: Value) -> Value {
        self.http
            .post(format!("{}/", self.base))
            .header("A2A-Version", "1.0")
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn say(&self, text: &str, context: Option<&str>, task: Option<&str>) -> Value {
        // Unset fields are left out: the SDK rejects an explicit null.
        let mut message = json!({
            "messageId": uuid(), "role": "ROLE_USER", "parts": [{"text": text}],
        });
        if let Some(context) = context {
            message["contextId"] = json!(context);
        }
        if let Some(task) = task {
            message["taskId"] = json!(task);
        }
        self.rpc("SendMessage", json!({"message": message})).await
    }
}

fn uuid() -> String {
    format!("m-{}", free_port())
}

fn reply_text(task: &Value) -> String {
    task["artifacts"][0]["parts"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

#[tokio::test]
async fn card_and_a_completed_task() {
    let (url, _) = mock(vec![Step::Final("hello from a2a")]).await;
    let s = serve(&url, &temp_dir("a2a-work"), &[], false).await;

    let card: Value = s
        .http
        .get(format!("{}/.well-known/agent-card.json", s.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    for field in [
        "name",
        "description",
        "supportedInterfaces",
        "version",
        "capabilities",
        "defaultInputModes",
        "defaultOutputModes",
        "skills",
    ] {
        assert!(!card[field].is_null(), "card lacks {field}: {card}");
    }
    assert_eq!(card["supportedInterfaces"][0]["protocolBinding"], "JSONRPC");
    assert_eq!(card["capabilities"]["streaming"], true);

    let r = s.say("hi", None, None).await;
    let task = &r["result"]["task"];
    assert_eq!(task["status"]["state"], "TASK_STATE_COMPLETED", "{r}");
    assert_eq!(reply_text(task), "hello from a2a");

    let id = task["id"].as_str().unwrap();
    let got = s.rpc("GetTask", json!({"id": id})).await;
    assert_eq!(got["result"]["id"], id);
    let list = s.rpc("ListTasks", json!({})).await;
    assert_eq!(list["result"]["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(list["result"]["nextPageToken"], "");
}

#[tokio::test]
async fn errors_use_the_a2a_codes() {
    let (url, _) = mock(vec![Step::Final("x")]).await;
    let s = serve(&url, &temp_dir("a2a-work"), &[], false).await;
    let code = |v: &Value| v["error"]["code"].as_i64().unwrap();
    assert_eq!(code(&s.rpc("GetTask", json!({"id": "nope"})).await), -32001);
    assert_eq!(
        code(&s.rpc("CancelTask", json!({"id": "nope"})).await),
        -32001
    );
    assert_eq!(
        code(&s.rpc("CreateTaskPushNotificationConfig", json!({})).await),
        -32003
    );
    assert_eq!(code(&s.rpc("Nope", json!({})).await), -32601);
    assert_eq!(code(&s.rpc("SendMessage", json!({})).await), -32602);
    let bad = s
        .http
        .post(format!("{}/", s.base))
        .header("A2A-Version", "1.0")
        .body("{")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(code(&bad), -32700);
}

#[tokio::test]
async fn a_content_filter_is_rejected() {
    let (url, _) = mock(vec![Step::ContentFilter]).await;
    let s = serve(&url, &temp_dir("a2a-work"), &[], false).await;
    let r = s.say("hi", None, None).await;
    assert_eq!(
        r["result"]["task"]["status"]["state"], "TASK_STATE_REJECTED",
        "{r}"
    );
}

#[tokio::test]
async fn streaming_ends_on_a_terminal_status() {
    let (url, _) = mock(vec![Step::Final("streamed")]).await;
    let s = serve(&url, &temp_dir("a2a-work"), &[], false).await;
    let body = json!({"jsonrpc": "2.0", "id": 7, "method": "SendStreamingMessage",
        "params": {"message": {"messageId": "m1", "role": "ROLE_USER", "parts": [{"text": "hi"}]}}});
    let resp = s
        .http
        .post(format!("{}/", s.base))
        .header("A2A-Version", "1.0")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert!(resp.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/event-stream"));
    let text = resp.text().await.unwrap();
    let events: Vec<Value> = text
        .lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .map(|d| serde_json::from_str(d.trim()).unwrap())
        .collect();
    assert!(
        events[0]["result"]["task"].is_object(),
        "first event is the task: {text}"
    );
    assert!(events.iter().all(|e| e["id"] == 7));
    let last = events.last().unwrap();
    assert_eq!(
        last["result"]["statusUpdate"]["status"]["state"],
        "TASK_STATE_COMPLETED"
    );
    assert!(events
        .iter()
        .any(|e| e["result"]["artifactUpdate"].is_object()));
}

#[tokio::test]
async fn a_mutating_tool_waits_for_the_caller() {
    let work = temp_dir("a2a-work");
    let (url, _) = mock(vec![
        Step::ToolCall {
            name: "write_file",
            arguments: json!({"path": "out.txt", "content": "hi"}),
        },
        Step::Final("written"),
    ])
    .await;
    let s = serve(&url, &work, &[], false).await;

    let r = s.say("write it", None, None).await;
    let task = &r["result"]["task"];
    assert_eq!(task["status"]["state"], "TASK_STATE_INPUT_REQUIRED", "{r}");
    assert!(!work.join("out.txt").exists(), "ran before approval");
    assert!(task["status"]["message"]["parts"][1]["data"]["permission"]["options"].is_array());
    let (id, ctx) = (
        task["id"].as_str().unwrap(),
        task["contextId"].as_str().unwrap(),
    );

    let garbled = s.say("maybe?", Some(ctx), Some(id)).await;
    assert_eq!(
        garbled["result"]["task"]["status"]["state"], "TASK_STATE_INPUT_REQUIRED",
        "{garbled}"
    );
    assert!(
        !work.join("out.txt").exists(),
        "ran on an unreadable answer"
    );

    let done = s.say("allow", Some(ctx), Some(id)).await;
    assert_eq!(
        done["result"]["task"]["status"]["state"], "TASK_STATE_COMPLETED",
        "{done}"
    );
    assert_eq!(std::fs::read_to_string(work.join("out.txt")).unwrap(), "hi");
}

#[tokio::test]
async fn rejecting_runs_nothing_and_cancel_ends_a_waiting_task() {
    let work = temp_dir("a2a-work");
    let (url, _) = mock(vec![
        Step::ToolCall {
            name: "write_file",
            arguments: json!({"path": "no.txt", "content": "x"}),
        },
        Step::Final("ok"),
    ])
    .await;
    let s = serve(&url, &work, &[], false).await;

    let r = s.say("write", None, None).await;
    let (id, ctx) = (
        r["result"]["task"]["id"].as_str().unwrap().to_string(),
        r["result"]["task"]["contextId"]
            .as_str()
            .unwrap()
            .to_string(),
    );
    let done = s.say("reject", Some(&ctx), Some(&id)).await;
    assert_eq!(
        done["result"]["task"]["status"]["state"], "TASK_STATE_COMPLETED",
        "{done}"
    );
    assert!(!work.join("no.txt").exists());
    let again = s.rpc("CancelTask", json!({"id": id})).await;
    assert_eq!(again["error"]["code"], -32002);

    let (url, _) = mock(vec![
        Step::ToolCall {
            name: "write_file",
            arguments: json!({"path": "no.txt", "content": "x"}),
        },
        Step::Final("ok"),
    ])
    .await;
    let s = serve(&url, &work, &[], false).await;
    let r = s.say("write", None, None).await;
    let id = r["result"]["task"]["id"].as_str().unwrap();
    let c = s.rpc("CancelTask", json!({"id": id})).await;
    assert_eq!(c["result"]["status"]["state"], "TASK_STATE_CANCELED", "{c}");
    assert!(!work.join("no.txt").exists());
}

#[tokio::test]
async fn one_agent_messages_another() {
    // B answers with a fact; A calls B through a2a_send_message, then repeats what it heard.
    let (b_url, _) = mock(vec![Step::Final("the answer is 42")]).await;
    let b = serve(&b_url, &temp_dir("a2a-work"), &[], false).await;

    let (a_url, a_stats) = mock(vec![
        Step::ToolCall {
            name: "a2a_send_message",
            arguments: json!({"agent": "bee", "text": "what is the answer?"}),
        },
        Step::Final("relayed"),
    ])
    .await;
    let peers = format!("bee={}/.well-known/agent-card.json", b.base);
    let a = serve(
        &a_url,
        &temp_dir("a2a-work"),
        &[("A2ADEMO_A2A_PEERS", peers)],
        true,
    )
    .await;

    let r = a.say("ask bee", None, None).await;
    assert_eq!(
        r["result"]["task"]["status"]["state"], "TASK_STATE_COMPLETED",
        "{r}"
    );

    let payloads = a_stats.payloads.lock().unwrap();
    let names: Vec<&str> = payloads[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["function"]["name"].as_str())
        .collect();
    assert!(
        names.contains(&"a2a_send_message") && names.contains(&"a2a_list_agents"),
        "{names:?}"
    );
    let tool_result = payloads[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap();
    let content = tool_result["content"].as_str().unwrap();
    assert!(content.contains("the answer is 42"), "{content}");
    assert!(
        content.contains("TASK_STATE_COMPLETED") || content.contains("Completed"),
        "{content}"
    );
}

#[tokio::test]
async fn a_bearer_token_guards_everything_but_the_card() {
    let (b_url, _) = mock(vec![Step::Final("secret answer")]).await;
    let b = serve(
        &b_url,
        &temp_dir("a2a-work"),
        &[("A2ADEMO_A2A_TOKEN", "s3cret".to_string())],
        false,
    )
    .await;
    let card = format!("{}/.well-known/agent-card.json", b.base);
    assert!(b
        .http
        .get(&card)
        .send()
        .await
        .unwrap()
        .status()
        .is_success());
    let refused = b
        .http
        .post(format!("{}/", b.base))
        .header("A2A-Version", "1.0")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "ListTasks", "params": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 401);

    // A peer configured with the token gets through.
    let (a_url, a_stats) = mock(vec![
        Step::ToolCall {
            name: "a2a_send_message",
            arguments: json!({"agent": "bee", "text": "tell me"}),
        },
        Step::Final("relayed"),
    ])
    .await;
    let peers = json!([{"name": "bee", "cardUrl": card, "token": "s3cret"}]).to_string();
    let a = serve(
        &a_url,
        &temp_dir("a2a-work"),
        &[("A2ADEMO_A2A_PEERS", peers)],
        true,
    )
    .await;
    a.say("ask bee", None, None).await;
    let payloads = a_stats.payloads.lock().unwrap();
    let heard = payloads[1]["messages"].to_string();
    assert!(heard.contains("secret answer"), "{heard}");
}

#[tokio::test]
async fn a_context_keeps_its_conversation() {
    let (url, stats) = mock(vec![Step::Final("noted")]).await;
    let s = serve(&url, &temp_dir("a2a-work"), &[], false).await;
    let first = s.say("my name is Priya", None, None).await;
    let context = first["result"]["task"]["contextId"].as_str().unwrap();
    let second = s.say("who am I?", Some(context), None).await;
    assert_eq!(
        second["result"]["task"]["status"]["state"], "TASK_STATE_COMPLETED",
        "{second}"
    );
    let payloads = stats.payloads.lock().unwrap();
    let history = payloads[1]["messages"].to_string();
    assert!(history.contains("my name is Priya"), "{history}");
}

#[cfg(unix)]
#[tokio::test]
async fn canceling_a_running_turn_frees_the_context() {
    let (url, _) = mock(vec![
        Step::ToolCall {
            name: "run_command",
            arguments: json!({"command": "/bin/sleep 30"}),
        },
        Step::Final("done"),
    ])
    .await;
    let shell = [("PATH", "/bin:/usr/bin".to_string())];
    let s = serve(&url, &temp_dir("a2a-work"), &shell, true).await;
    let started = s
        .rpc(
            "SendMessage",
            json!({
                "message": {"messageId": "m1", "role": "ROLE_USER", "parts": [{"text": "wait"}]},
                "configuration": {"returnImmediately": true},
            }),
        )
        .await;
    let task = &started["result"]["task"];
    let (id, context) = (
        task["id"].as_str().unwrap().to_string(),
        task["contextId"].as_str().unwrap().to_string(),
    );
    tokio::time::sleep(Duration::from_millis(500)).await;

    let before = std::time::Instant::now();
    let canceled = s.rpc("CancelTask", json!({"id": id})).await;
    assert_eq!(
        canceled["result"]["status"]["state"], "TASK_STATE_CANCELED",
        "{canceled}"
    );
    // The command is stopped, so the same conversation takes a new task.
    for _ in 0..50 {
        let next = s.say("again", Some(&context), None).await;
        if next["result"]["task"]["status"]["state"] == "TASK_STATE_COMPLETED" {
            assert!(before.elapsed() < Duration::from_secs(20));
            let got = s.rpc("GetTask", json!({"id": id})).await;
            assert_eq!(got["result"]["status"]["state"], "TASK_STATE_CANCELED");
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the context stayed busy after the cancel");
}

fn envelope() -> (&'static str, String) {
    ("A2ADEMO_ENVELOPE", "1".into())
}

#[tokio::test]
async fn a_reply_hook_shapes_the_artifact_and_nothing_streams_before_it() {
    let (url, _) = mock(vec![Step::Final("raw model text")]).await;
    let s = serve(&url, &temp_dir("a2a-work"), &[envelope()], false).await;
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "SendStreamingMessage",
        "params": {"message": {"messageId": "m1", "role": "ROLE_USER", "parts": [{"text": "hi"}]}}});
    let text = s
        .http
        .post(format!("{}/", s.base))
        .header("A2A-Version", "1.0")
        .json(&body)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let events: Vec<Value> = text
        .lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .map(|d| serde_json::from_str(d.trim()).unwrap())
        .collect();
    let artifacts: Vec<&Value> = events
        .iter()
        .filter_map(|e| e["result"].get("artifactUpdate"))
        .collect();
    assert_eq!(artifacts.len(), 1, "only the hook's artifact: {text}");
    let parts = &artifacts[0]["artifact"]["parts"];
    assert_eq!(parts[0]["text"], "completed: raw model text");
    assert_eq!(parts[1]["data"]["prompt"], "hi");
}

#[tokio::test]
async fn a_reply_hook_answers_when_the_agent_cannot() {
    // Nothing listens on the endpoint, then no key at all.
    let dead = format!("http://127.0.0.1:{}/v1", free_port());
    for extra in [
        vec![envelope()],
        vec![envelope(), ("ONDE_API_KEY", String::new())],
    ] {
        let s = serve(&dead, &temp_dir("a2a-work"), &extra, false).await;
        let r = s.say("hi", None, None).await;
        let task = &r["result"]["task"];
        assert_eq!(task["status"]["state"], "TASK_STATE_COMPLETED", "{r}");
        assert_eq!(task["artifacts"][0]["parts"][1]["data"]["kind"], "failed");
    }
}

#[tokio::test]
async fn a_hung_model_times_out() {
    // Accepts the connection and never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", silent.local_addr().unwrap());
    let extra = [envelope(), ("A2ADEMO_TURN_TIMEOUT_MS", "500".into())];
    let s = serve(&url, &temp_dir("a2a-work"), &extra, false).await;
    let r = s.say("hi", None, None).await;
    assert_eq!(
        reply_text(&r["result"]["task"]),
        "failed: the turn timed out",
        "{r}"
    );
}
