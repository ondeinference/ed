import pytest

import edagents as ed


def test_run_returns_the_reply_and_sends_the_prompt(model, make_agent):
    agent = make_agent(system_prompt=lambda ctx: f"Surface: {ctx.surface}")
    assert agent.run("hi") == "hello"
    messages = model.requests[-1]["messages"]
    assert messages[0] == {"role": "system", "content": "Surface: acp"}


def test_a_read_only_tool_runs_without_approval(model, make_agent):
    asked = []

    @ed.tool(risk="read_only")
    def read_shift(day: str, limit: int | None = None) -> dict:
        """The shift on one day."""
        asked.append(day)
        return {"day": day, "staff": ["Elin"]}

    model.steps = [("read_shift", {"day": "mon"}), "done"]
    assert make_agent(tools=[read_shift]).run("who?") == "done"
    assert asked == ["mon"]
    assert "Elin" in model.requests[-1]["messages"][-1]["content"]
    schema = model.requests[0]["tools"][0]["function"]
    assert schema["description"] == "The shift on one day."
    assert schema["parameters"]["required"] == ["day"]


@pytest.mark.parametrize("auto_approve", [False, True])
def test_a_mutating_tool_needs_approval(model, make_agent, auto_approve):
    ran = []

    @ed.tool
    def pay(amount: int) -> str:
        ran.append(amount)
        return "paid"

    model.steps = [("pay", {"amount": 5}), "done"]
    make_agent(tools=[pay]).run("pay", auto_approve=auto_approve)
    assert ran == ([5] if auto_approve else [])


def test_a_raising_tool_is_reported_to_the_model(model, make_agent):
    @ed.tool(risk="read_only")
    def broken() -> str:
        raise RuntimeError("fridge sensor offline")

    model.steps = [("broken", {}), "done"]
    assert make_agent(tools=[broken]).run("check") == "done"
    assert "fridge sensor offline" in model.requests[-1]["messages"][-1]["content"]


def test_a_raising_system_prompt_never_reaches_the_model(model, make_agent):
    def prompt(ctx):
        raise OSError("no evidence")

    with pytest.raises(ed.AgentError):
        make_agent(system_prompt=prompt).run("hi")
    assert model.requests == []


def test_no_key_is_an_error(model, make_agent, monkeypatch):
    monkeypatch.delenv("OPENAI_API_KEY")
    with pytest.raises(ed.AgentError):
        make_agent().run("hi")


def test_an_undecorated_tool_is_refused(make_agent):
    with pytest.raises(TypeError):
        make_agent(tools=[len])
