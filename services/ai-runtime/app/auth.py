# Copyright © 2026 北京祺智科技有限公司. All rights reserved.
# https://www.qzso.com/ · managecode@gmail.com

"""Service-to-service Bearer authentication middleware for Trigix AI Runtime.

Mirrors the Browser Runtime trust boundary (`BROWSER_RUNTIME_AUTH_TOKEN`):
- When `AI_RUNTIME_AUTH_TOKEN` is configured, every non-health endpoint
  requires `Authorization: Bearer <token>` verified in constant time.
- When `AI_RUNTIME_ENV=production` (or `TRIGIX_ENV=production`), a missing or
  weak (< 32 chars) token fails closed both at startup and on every request.
- `/healthz` remains accessible for container liveness/readiness probes.

Implemented as a pure ASGI middleware (rather than Starlette's
`BaseHTTPMiddleware`) so SSE streaming responses and cooperative task
cancellation (`DELETE /v1/executions/{id}`) pass through without buffering
or task-group interference.
"""

from __future__ import annotations

import hmac
import json
import os
from typing import Any

MIN_PRODUCTION_TOKEN_LENGTH = 32
EXEMPT_PATHS = frozenset({"/healthz"})


def is_production() -> bool:
    for env_key in ("AI_RUNTIME_ENV", "TRIGIX_ENV", "APP_ENV"):
        val = os.environ.get(env_key, "").strip().lower()
        if val:
            return val == "production"
    return False


def configured_auth_token() -> str:
    return os.environ.get("AI_RUNTIME_AUTH_TOKEN", "").strip()


def validate_auth_config() -> None:
    """Fail fast on startup when production mode lacks a strong shared token."""
    if is_production() and len(configured_auth_token()) < MIN_PRODUCTION_TOKEN_LENGTH:
        raise RuntimeError(
            f"AI_RUNTIME_AUTH_TOKEN must be configured (>= {MIN_PRODUCTION_TOKEN_LENGTH} chars) in production"
        )


def valid_bearer(authorization: str | None, expected: str) -> bool:
    if not authorization or not expected:
        return False
    parts = authorization.strip().split(None, 1)
    if len(parts) != 2 or parts[0].lower() != "bearer":
        return False
    provided = parts[1].strip()
    if not provided:
        return False
    return hmac.compare_digest(provided.encode("utf-8"), expected.encode("utf-8"))


async def _send_json_error(
    send: Any,
    status: int,
    detail: str,
    *,
    www_authenticate: bool = False,
) -> None:
    body = json.dumps({"detail": detail}).encode("utf-8")
    headers: list[tuple[bytes, bytes]] = [
        (b"content-type", b"application/json"),
        (b"content-length", str(len(body)).encode("ascii")),
    ]
    if www_authenticate:
        headers.append((b"www-authenticate", b"Bearer"))
    await send({"type": "http.response.start", "status": status, "headers": headers})
    await send({"type": "http.response.body", "body": body})


class AiRuntimeAuthMiddleware:
    """Pure ASGI middleware enforcing `AI_RUNTIME_AUTH_TOKEN`."""

    def __init__(self, app: Any) -> None:
        self.app = app

    async def __call__(self, scope: dict[str, Any], receive: Any, send: Any) -> None:
        if scope.get("type") != "http":
            await self.app(scope, receive, send)
            return

        path = scope.get("path", "")
        if path in EXEMPT_PATHS:
            await self.app(scope, receive, send)
            return

        expected = configured_auth_token()
        if is_production() and len(expected) < MIN_PRODUCTION_TOKEN_LENGTH:
            await _send_json_error(
                send,
                503,
                f"AI_RUNTIME_AUTH_TOKEN must be configured (>= {MIN_PRODUCTION_TOKEN_LENGTH} chars) in production",
            )
            return

        if expected:
            auth_header: str | None = None
            for raw_name, raw_val in scope.get("headers", ()):
                if raw_name.lower() == b"authorization":
                    auth_header = raw_val.decode("latin-1")
                    break
            if not valid_bearer(auth_header, expected):
                await _send_json_error(send, 401, "Unauthorized", www_authenticate=True)
                return

        await self.app(scope, receive, send)
