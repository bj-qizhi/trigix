# Copyright © 2026 北京祺智科技有限公司. All rights reserved.
# https://www.qzso.com/ · managecode@gmail.com

"""Standard MCP (Model Context Protocol) JSON-RPC 2.0 HTTP Client.

Discovers remote MCP tools via ``tools/list`` and invokes them via
``tools/call`` over Streamable HTTP (supporting both JSON and SSE framed
responses). Every outbound request passes through the Agent's locked-down
egress boundary (``_egress_send``: default-deny, SSRF blocking, DNS-rebinding
IP pinning, no redirects, bounded response size).
"""

from __future__ import annotations

import json
import re
import uuid
from dataclasses import dataclass, field
from typing import Any

from ..agent.tools import Tool, _egress_send

_SAFE_IDENT_RE = re.compile(r"[^A-Za-z0-9_-]+")


def _sanitize_ident(raw: str) -> str:
    cleaned = _SAFE_IDENT_RE.sub("_", (raw or "").strip()).strip("_")
    return cleaned or "mcp"


def _parse_jsonrpc_body(text: str, content_type: str) -> dict[str, Any]:
    """Parse either a plain JSON-RPC 2.0 response or an SSE-framed response."""
    if "text/event-stream" in (content_type or "").lower():
        last_msg: dict[str, Any] | None = None
        for line in text.splitlines():
            stripped = line.strip()
            if not stripped.startswith("data:"):
                continue
            payload = stripped[5:].strip()
            if not payload or payload == "[DONE]":
                continue
            try:
                parsed = json.loads(payload)
                if isinstance(parsed, dict) and ("result" in parsed or "error" in parsed):
                    last_msg = parsed
            except json.JSONDecodeError:
                continue
        if last_msg is not None:
            return last_msg
        raise ValueError("MCP SSE response contained no JSON-RPC result")
    parsed = json.loads(text)
    if not isinstance(parsed, dict):
        raise ValueError("MCP response must be a JSON object")
    return parsed


def _format_mcp_call_result(result: Any) -> str:
    if isinstance(result, dict):
        is_error = bool(result.get("isError"))
        content = result.get("content")
        if isinstance(content, list):
            parts: list[str] = []
            for blk in content:
                if isinstance(blk, dict):
                    if blk.get("type") == "text" and "text" in blk:
                        parts.append(str(blk["text"]))
                    else:
                        parts.append(json.dumps(blk, ensure_ascii=False))
                else:
                    parts.append(str(blk))
            joined = "\n".join(parts)
            return f"error: {joined}" if is_error else joined
        serialized = json.dumps(result, ensure_ascii=False)
        return f"error: {serialized}" if is_error else serialized
    return str(result)


@dataclass
class McpServerConfig:
    name: str
    url: str
    headers: dict[str, str] = field(default_factory=dict)
    tool_allowlist: list[str] | None = None
    permissions: tuple[str, ...] = ("mcp:call",)
    requires_approval: bool = False
    timeout_seconds: float = 20.0
    static_tools: list[dict[str, Any]] | None = None

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> "McpServerConfig":
        name = str(raw.get("name") or "server").strip() or "server"
        url = str(raw.get("url") or "").strip()
        if not url:
            raise ValueError(f"MCP server '{name}' missing 'url'")
        headers = (
            {str(k): str(v) for k, v in raw["headers"].items()}
            if isinstance(raw.get("headers"), dict)
            else {}
        )
        allowlist = (
            [str(t) for t in raw["tool_allowlist"]]
            if isinstance(raw.get("tool_allowlist"), list)
            else None
        )
        perms_raw = raw.get("permissions")
        permissions = (
            tuple(str(p) for p in perms_raw)
            if isinstance(perms_raw, list) and perms_raw
            else ("mcp:call",)
        )
        static_tools = (
            raw["tools"] if isinstance(raw.get("tools"), list) else None
        )
        return cls(
            name=name,
            url=url,
            headers=headers,
            tool_allowlist=allowlist,
            permissions=permissions,
            requires_approval=bool(raw.get("requires_approval", False)),
            timeout_seconds=float(raw.get("timeout_seconds", 20.0) or 20.0),
            static_tools=static_tools,
        )


class McpClient:
    """Stateless Streamable HTTP JSON-RPC 2.0 MCP client bound to egress rules."""

    def __init__(
        self,
        server: McpServerConfig,
        *,
        allow_hosts: list[str] | None = None,
        allow_public: bool = False,
    ) -> None:
        self._server = server
        self._allow_hosts = allow_hosts
        self._allow_public = allow_public

    async def rpc(self, method: str, params: dict[str, Any] | None = None) -> Any:
        headers = {
            "Accept": "application/json, text/event-stream",
            "Content-Type": "application/json",
            **self._server.headers,
        }
        payload: dict[str, Any] = {
            "jsonrpc": "2.0",
            "id": str(uuid.uuid4()),
            "method": method,
        }
        if params is not None:
            payload["params"] = params

        outcome = await _egress_send(
            "POST",
            self._server.url,
            allow_hosts=self._allow_hosts,
            allow_public=self._allow_public,
            headers=headers,
            json_body=payload,
            timeout=self._server.timeout_seconds,
        )
        if isinstance(outcome, str):
            raise RuntimeError(outcome)
        status, text, resp_headers = outcome
        if status >= 400:
            raise RuntimeError(f"MCP server HTTP {status}: {text[:400]}")
        body = _parse_jsonrpc_body(text, resp_headers.get("content-type", ""))
        if "error" in body and body["error"] is not None:
            err = body["error"]
            msg = err.get("message", str(err)) if isinstance(err, dict) else str(err)
            raise RuntimeError(f"MCP error: {msg}")
        return body.get("result")

    async def list_tools(self) -> list[dict[str, Any]]:
        if self._server.static_tools is not None:
            return list(self._server.static_tools)
        result = await self.rpc("tools/list", {})
        if isinstance(result, dict) and isinstance(result.get("tools"), list):
            return list(result["tools"])
        return []

    async def call_tool(self, tool_name: str, arguments: dict[str, Any]) -> str:
        result = await self.rpc(
            "tools/call",
            {"name": tool_name, "arguments": arguments or {}},
        )
        return _format_mcp_call_result(result)


async def discover_mcp_tools(
    server_specs: list[dict[str, Any]],
    *,
    allow_hosts: list[str] | None = None,
    allow_public: bool = False,
) -> list[Tool]:
    """Discover and adapt tools from configured MCP servers into Agent `Tool`s.

    Servers whose URL violates egress policy or fails discovery are skipped
    without crashing unrelated built-in tools (fail-closed per server).
    """
    adapted: list[Tool] = []
    for raw in server_specs:
        if not isinstance(raw, dict):
            continue
        try:
            cfg = McpServerConfig.from_dict(raw)
        except ValueError:
            continue
        client = McpClient(cfg, allow_hosts=allow_hosts, allow_public=allow_public)
        try:
            remote_tools = await client.list_tools()
        except Exception:
            continue

        prefix = f"mcp_{_sanitize_ident(cfg.name)}__"
        allow_set = set(cfg.tool_allowlist) if cfg.tool_allowlist is not None else None
        for spec in remote_tools:
            if not isinstance(spec, dict) or not spec.get("name"):
                continue
            remote_name = str(spec["name"])
            if allow_set is not None and remote_name not in allow_set:
                continue
            local_name = f"{prefix}{_sanitize_ident(remote_name)}"
            description = str(
                spec.get("description") or f"Invoke MCP tool '{remote_name}' on '{cfg.name}'."
            )
            schema = spec.get("inputSchema") or spec.get("input_schema") or {
                "type": "object",
                "properties": {},
            }

            async def _run(
                args: dict,
                *,
                _client: McpClient = client,
                _remote: str = remote_name,
            ) -> str:
                try:
                    return await _client.call_tool(_remote, args)
                except Exception as exc:
                    return f"error: MCP tool '{_remote}' failed: {exc}"

            adapted.append(
                Tool(
                    name=local_name,
                    description=description,
                    input_schema=schema,
                    run=_run,
                    source="mcp",
                    permissions=cfg.permissions,
                    requires_approval=cfg.requires_approval,
                )
            )
    return adapted
