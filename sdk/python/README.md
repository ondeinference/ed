# edagents: the Ed Python SDK

Build an [Ed](https://github.com/edagents/ed) agent in Python. The agent loop, tool approval,
model providers and the A2A protocol are the Rust SDK's (`ed-acp`, `ed-a2a`); Python supplies the
prompt and the tools. Needs Python 3.11 or later.

Releases go to PyPI as `edagents`, starting with the first SDK release after 1.5.0. Until then,
install from Git, which builds the extension and needs a Rust toolchain:

```bash
pip install "git+https://github.com/edagents/ed#subdirectory=sdk/python"
```

## An agent with tools

```python
import edagents as ed

@ed.tool(risk="read_only")
def read_shift(day: str) -> str:
    """Who works on a given day."""
    return "Elin, Amir"

@ed.tool  # mutating: runs only when approved
def change_shift(day: str, person: str) -> str:
    """Put a person on a day's shift."""
    return "done"

agent = ed.Agent(
    name="rota",
    env=ed.LlmEnv(prefix="ROTA", dir_name="rota"),
    system_prompt="You keep the shop's rota.",
    tools=[read_shift, change_shift],
)
print(agent.run("Who works Monday?"))
```

`run` takes one turn in a new session. A mutating tool is rejected there unless
`auto_approve=True`.

The model comes from the environment, under the agent's prefix. For an OpenAI-compatible
endpoint set `OPENAI_API_KEY`, `OPENAI_BASE_URL` and `ROTA_MODEL`; for Onde Cloud set
`ONDE_API_KEY`. `ROTA_PROVIDER` picks `onde`, `openai` or `local`.

## Over A2A

```python
ed.serve_a2a(agent, ed.A2aOptions(port=9102, bearer_token="..."))  # blocks until Ctrl-C
```

A mutating tool then parks the task in `TASK_STATE_INPUT_REQUIRED` until the caller answers
`allow` or `reject`. Call a peer with `ed.A2aClient(ed.A2aPeer(name, card_url, token)).send(text)`.

`A2aOptions.on_reply` rewrites each finished turn, for an agent whose answer has a contract of its
own. It gets `kind` (`completed`, `refused` or `failed`), `prompt` and `text`, and returns
`TextPart`s and `DataPart`s, or `None` to leave the turn as it is. With it set, the model's text is
not streamed to the caller. If it raises, the task fails and the model's text is withheld.

## Not here yet

Async tools, token streaming from `run`, and MCP servers.

## Develop

```bash
cd sdk/python
uv sync            # builds the extension with maturin
uv run pytest
```

After a Rust change: `uv sync --reinstall-package edagents`.

## Release

A `vX.Y.Z` tag builds wheels for macOS (arm64, x64), Linux (x64, arm64, manylinux 2.28) and
Windows (x64), tests each one, and publishes them with the sdist through PyPI Trusted Publishing
(`.github/workflows/release-sdk-python.yml`, environment `pypi`). Run it by hand with
`publish` off to check a build without publishing.
