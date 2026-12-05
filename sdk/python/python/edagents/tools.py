"""`@tool`: a Python function the model may call, with a JSON schema from its type hints."""

from __future__ import annotations

import inspect
import json
import types
from collections.abc import Callable
from dataclasses import dataclass
from typing import Any, Literal, Union, get_args, get_origin, get_type_hints

_SIMPLE = {str: "string", int: "integer", float: "number", bool: "boolean"}
RISKS = ("read_only", "mutating")


@dataclass(frozen=True)
class Tool:
    name: str
    description: str
    parameters: dict[str, Any]
    risk: str
    function: Callable[..., Any]

    def invoke(self, arguments: str) -> str:
        args = json.loads(arguments or "{}")
        result = self.function(**args)
        return result if isinstance(result, str) else json.dumps(result)

    def native(self) -> tuple[str, str, str, bool, Callable[[str], str]]:
        return (
            self.name,
            self.description,
            json.dumps(self.parameters),
            self.risk != "read_only",
            self.invoke,
        )


def tool(
    function: Callable[..., Any] | None = None,
    *,
    risk: str = "mutating",
    name: str | None = None,
    description: str | None = None,
):
    """Mark a function as a tool. Only `risk="read_only"` runs without approval."""
    if risk not in RISKS:
        raise ValueError(f"risk must be one of {RISKS}, not {risk!r}")

    def mark(f: Callable[..., Any]) -> Callable[..., Any]:
        if inspect.iscoroutinefunction(f):
            raise TypeError(f"{f.__name__}: async tools are not supported yet")
        f.__ed_tool__ = Tool(
            name=name or f.__name__,
            description=description or inspect.getdoc(f) or f.__name__,
            parameters=schema_of(f),
            risk=risk,
            function=f,
        )
        return f

    return mark(function) if function else mark


def schema_of(function: Callable[..., Any]) -> dict[str, Any]:
    hints = get_type_hints(function)
    properties, required = {}, []
    for param in inspect.signature(function).parameters.values():
        if param.kind not in (param.POSITIONAL_OR_KEYWORD, param.KEYWORD_ONLY):
            raise TypeError(f"{function.__name__}: {param.name} must be passable by name")
        properties[param.name] = _schema(hints.get(param.name, str), param.name)
        if param.default is param.empty:
            required.append(param.name)
    return {"type": "object", "properties": properties, "required": required}


def _schema(hint: Any, where: str) -> dict[str, Any]:
    if hint in _SIMPLE:
        return {"type": _SIMPLE[hint]}
    origin, args = get_origin(hint), get_args(hint)
    if hint is list or origin is list:
        return {"type": "array", **({"items": _schema(args[0], where)} if args else {})}
    if hint is dict or origin is dict:
        return {"type": "object"}
    if origin is Literal:
        return {"enum": list(args)}
    if origin in (Union, types.UnionType):
        rest = [a for a in args if a is not type(None)]
        if len(rest) == 1:
            return _schema(rest[0], where)
    raise TypeError(f"no JSON schema for {where}: {hint!r}")
