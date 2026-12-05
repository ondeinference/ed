import json
import urllib.error
import urllib.request

import pytest

import edagents as ed


def test_a_round_trip(model, make_agent, serve):
    skill = ed.AgentSkill("greet", "Greet", "Says hello.", tags=["hi"])
    handle, client = serve(make_agent(display_name="Tester"), skills=[skill])
    with urllib.request.urlopen(f"{handle.url}/.well-known/agent-card.json") as r:
        card = json.load(r)
    assert card["name"] == "Tester"
    assert card["skills"][0]["id"] == "greet"
    reply = client.send("hi")
    assert (reply.state, reply.text) == ("TASK_STATE_COMPLETED", "hello")


def test_the_token_is_required(model, make_agent, serve):
    handle, client = serve(make_agent(), bearer_token="s3cret")
    request = urllib.request.Request(f"{handle.url}/", data=b"{}")
    with pytest.raises(urllib.error.HTTPError) as error:
        urllib.request.urlopen(request)
    assert error.value.code == 401
    assert client.send("hi").text == "hello"


def test_a_mutating_tool_waits_for_the_caller(model, make_agent, serve):
    ran = []

    @ed.tool
    def pay(amount: int) -> str:
        ran.append(amount)
        return "paid"

    model.steps = [("pay", {"amount": 5}), "done"]
    _, client = serve(make_agent(tools=[pay]))
    asked = client.send("pay")
    assert asked.state == "TASK_STATE_INPUT_REQUIRED"
    assert ran == []
    done = client.send("allow", context_id=asked.context_id, task_id=asked.task_id)
    assert done.state == "TASK_STATE_COMPLETED"
    assert ran == [5]


def parts(reply):
    return [ed.TextPart(f"{reply.kind}: {reply.prompt}"), ed.DataPart({"said": reply.text})]


def test_on_reply_shapes_the_answer(model, make_agent, serve):
    _, client = serve(make_agent(), on_reply=parts)
    reply = client.send("hi")
    assert (reply.text, reply.data) == ("completed: hi", [{"said": "hello"}])


def test_on_reply_hears_about_failures(model, make_agent, serve, monkeypatch):
    monkeypatch.delenv("OPENAI_API_KEY")
    _, client = serve(make_agent(), on_reply=parts)
    reply = client.send("hi")
    assert reply.state == "TASK_STATE_COMPLETED"
    assert reply.text == "failed: hi"


def test_a_raising_on_reply_does_not_leak_the_model_text(model, make_agent, serve):
    def broken(reply):
        raise ValueError("bug")

    _, client = serve(make_agent(), on_reply=broken)
    reply = client.send("hi")
    assert reply.state == "TASK_STATE_FAILED"
    assert "hello" not in json.dumps(reply.task.get("artifacts"))
