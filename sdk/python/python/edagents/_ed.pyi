from collections.abc import Callable
from typing import Any

class AgentError(Exception): ...

class NativeAgent:
    def __init__(
        self,
        name: str,
        display_name: str,
        version: str,
        env: Any,
        system_prompt: Callable[[str, str], str],
        tools: list[tuple[str, str, str, bool, Callable[[str], str]]],
    ) -> None: ...
    def run(
        self,
        prompt: str,
        workdir: str | None = None,
        auto_approve: bool = False,
        timeout: float | None = None,
    ) -> str: ...

class ServerHandle:
    @property
    def url(self) -> str: ...
    def wait(self) -> None: ...
    def stop(self) -> None: ...

def serve(
    agent: NativeAgent,
    options: Any,
    on_reply: Callable[[str, str, str], list[tuple[str, str]] | None] | None = None,
) -> ServerHandle: ...
def send(peer: Any, text: str, context_id: str | None = None, task_id: str | None = None) -> str: ...
