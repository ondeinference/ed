"""Ed agents in Python: tools with approval, and A2A serving and calling, on the Rust SDK."""

from __future__ import annotations

import json
import logging
from collections.abc import Callable, Iterable, Sequence
from dataclasses import dataclass, field
from typing import Any

from . import _ed
from ._ed import AgentError, ServerHandle
from .tools import Tool, tool

__all__ = [
    "A2aClient",
    "A2aOptions",
    "A2aPeer",
    "A2aReply",
    "Agent",
    "AgentError",
    "AgentSkill",
    "DataPart",
    "LlmEnv",
    "PromptCtx",
    "ReplyInput",
    "ServerHandle",
    "TextPart",
    "Tool",
    "serve_a2a",
    "tool",
]

_log = logging.getLogger("edagents")


@dataclass(frozen=True)
class LlmEnv:
    """Where an agent's model settings come from: `<prefix>_PROVIDER`, `<prefix>_MODEL`, ..."""

    prefix: str
    dir_name: str
    default_model: str = ""


@dataclass(frozen=True)
class PromptCtx:
    """What a system prompt can be built from, every turn."""

    cwd: str
    surface: str


class Agent:
    """One agent: who it is, what it is told, and the tools it may call."""

    def __init__(
        self,
        *,
        name: str,
        env: LlmEnv,
        system_prompt: str | Callable[[PromptCtx], str],
        display_name: str | None = None,
        version: str = "0.1.0",
        tools: Iterable[Callable[..., Any]] = (),
    ):
        def prompt(cwd: str, surface: str) -> str:
            if isinstance(system_prompt, str):
                return system_prompt
            return system_prompt(PromptCtx(cwd, surface))

        specs = []
        for function in tools:
            spec = getattr(function, "__ed_tool__", None)
            if spec is None:
                raise TypeError(f"{function!r} is not decorated with @edagents.tool")
            specs.append(spec.native())
        self._native = _ed.NativeAgent(
            name, display_name or name, version, env, prompt, specs
        )

    def run(
        self,
        prompt: str,
        *,
        workdir: str | None = None,
        auto_approve: bool = False,
        timeout: float | None = None,
    ) -> str:
        """One turn in a new session. Mutating tools are rejected unless `auto_approve`."""
        return self._native.run(prompt, workdir, auto_approve, timeout)


@dataclass(frozen=True)
class AgentSkill:
    id: str
    name: str
    description: str
    tags: Sequence[str] = ()
    examples: Sequence[str] = ()


@dataclass(frozen=True)
class TextPart:
    text: str


@dataclass(frozen=True)
class DataPart:
    data: Any


@dataclass(frozen=True)
class ReplyInput:
    """A finished turn, as `on_reply` sees it."""

    kind: str  # "completed", "refused" or "failed"
    prompt: str
    text: str  # the model's reply, or the error


@dataclass
class A2aOptions:
    host: str = "127.0.0.1"
    port: int = 9999  # 0 picks a free port
    public_url: str | None = None
    description: str | None = None
    skills: Sequence[AgentSkill] = ()
    auto_approve: bool = False
    workdir: str | None = None
    bearer_token: str | None = field(default=None, repr=False)
    turn_timeout: float | None = None  # seconds
    on_reply: Callable[[ReplyInput], Sequence[TextPart | DataPart] | None] | None = None


def serve_a2a(agent: Agent, options: A2aOptions | None = None, *, block: bool = True) -> ServerHandle:
    """Serve `agent` over A2A. With `block=False`, return the handle at once."""
    options = options or A2aOptions()
    on_reply = options.on_reply

    def hook(kind: str, prompt: str, text: str) -> list[tuple[str, str]] | None:
        try:
            parts = on_reply(ReplyInput(kind, prompt, text))
            if parts is None:
                return None
            return [
                ("data", json.dumps(p.data)) if isinstance(p, DataPart) else ("text", p.text)
                for p in parts
            ]
        except Exception:
            _log.exception("on_reply failed")
            raise

    handle = _ed.serve(agent._native, options, hook if on_reply else None)
    if block:
        handle.wait()
    return handle


@dataclass(frozen=True)
class A2aPeer:
    name: str
    card_url: str  # usually <origin>/.well-known/agent-card.json
    token: str | None = field(default=None, repr=False)


@dataclass(frozen=True)
class A2aReply:
    """A task as it stands after one message."""

    state: str  # e.g. "TASK_STATE_COMPLETED"
    text: str
    data: list[Any]
    task_id: str
    context_id: str
    task: dict[str, Any] = field(repr=False)


class A2aClient:
    def __init__(self, peer: A2aPeer):
        self.peer = peer

    def send(self, text: str, *, context_id: str | None = None, task_id: str | None = None) -> A2aReply:
        """Send a message. `task_id` answers a task that is waiting for input."""
        task = json.loads(_ed.send(self.peer, text, context_id, task_id))
        status = task.get("status") or {}
        parts = [p for a in task.get("artifacts") or [] for p in a.get("parts") or []]
        if not parts:
            parts = (status.get("message") or {}).get("parts") or []
        return A2aReply(
            state=status.get("state", ""),
            text="\n".join(p["text"] for p in parts if "text" in p),
            data=[p["data"] for p in parts if "data" in p],
            task_id=task.get("id", ""),
            context_id=task.get("contextId", ""),
            task=task,
        )
