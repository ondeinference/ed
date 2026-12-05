"""A scripted OpenAI-compatible endpoint, and an environment that points at it."""

import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

import edagents as ed


class Model:
    def __init__(self):
        self.steps = ["hello"]  # a str is a final answer, a (name, args) tuple a tool call
        self.requests = []

        model = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                self._send("application/json", json.dumps({"data": [{"id": "scripted"}]}))

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["content-length"])))
                model.requests.append(body)
                done = sum(m["role"] == "tool" for m in body["messages"])
                step = model.steps[min(done, len(model.steps) - 1)]
                if isinstance(step, str):
                    delta, finish = {"content": step}, "stop"
                else:
                    call = {"name": step[0], "arguments": json.dumps(step[1])}
                    delta = {"tool_calls": [{"index": 0, "id": f"call_{done}", "function": call}]}
                    finish = "tool_calls"
                chunks = [{"delta": delta}, {"delta": {}, "finish_reason": finish}]
                events = "".join(f"data: {json.dumps({'choices': [c]})}\n\n" for c in chunks)
                self._send("text/event-stream", events + "data: [DONE]\n\n")

            def _send(self, content_type, text):
                data = text.encode()
                self.send_response(200)
                self.send_header("content-type", content_type)
                self.send_header("content-length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}/v1"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()


@pytest.fixture
def model(monkeypatch, tmp_path):
    scripted = Model()
    for name in ("ONDE_API_KEY", "OPENAI_MODEL", "HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("TEST_DATA_DIR", str(tmp_path / "data"))
    monkeypatch.setenv("TEST_PROVIDER", "openai")
    monkeypatch.setenv("TEST_MODEL", "scripted")
    monkeypatch.setenv("OPENAI_BASE_URL", scripted.url)
    monkeypatch.setenv("OPENAI_API_KEY", "test-key")
    yield scripted
    scripted.server.shutdown()


@pytest.fixture
def make_agent():
    def make(**kwargs):
        kwargs.setdefault("system_prompt", "You are a test.")
        return ed.Agent(name="test", env=ed.LlmEnv("TEST", "edagents-test"), **kwargs)

    return make


@pytest.fixture
def serve(tmp_path):
    handles = []

    def start(agent, **options):
        options.setdefault("workdir", str(tmp_path))
        handle = ed.serve_a2a(agent, ed.A2aOptions(port=0, **options), block=False)
        handles.append(handle)
        card = f"{handle.url}/.well-known/agent-card.json"
        return handle, ed.A2aClient(ed.A2aPeer("test", card, options.get("bearer_token")))

    yield start
    for handle in handles:
        handle.stop()
