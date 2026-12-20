# Copyright © 2026 北京祺智科技有限公司. All rights reserved.
# https://www.qzso.com/ · managecode@gmail.com

"""Tests for AI Runtime service-to-service Bearer authentication middleware."""

from __future__ import annotations

import pytest
from fastapi.testclient import TestClient

from app.auth import validate_auth_config
from app.main import app
from app.skills.registry import InMemorySkillRegistry
from app.skills.router import set_skill_registry

STRONG_TOKEN = "a" * 32
OTHER_TOKEN = "b" * 32


@pytest.fixture(autouse=True)
def _clean_auth_env(monkeypatch):
    monkeypatch.delenv("AI_RUNTIME_AUTH_TOKEN", raising=False)
    monkeypatch.delenv("AI_RUNTIME_ENV", raising=False)
    monkeypatch.delenv("TRIGIX_ENV", raising=False)
    monkeypatch.delenv("APP_ENV", raising=False)
    set_skill_registry(InMemorySkillRegistry())
    yield
    set_skill_registry(None)


def test_dev_mode_allows_unauthenticated_requests():
    client = TestClient(app)
    assert client.get("/healthz").status_code == 200
    assert client.get("/v1/skills", params={"tenant_id": "t1"}).status_code == 200


def test_configured_token_enforces_bearer_on_api_routes_and_exempts_healthz(monkeypatch):
    monkeypatch.setenv("AI_RUNTIME_AUTH_TOKEN", STRONG_TOKEN)
    client = TestClient(app)

    # /healthz remains unauthenticated for container probes.
    assert client.get("/healthz").status_code == 200

    # Missing, malformed, or wrong Bearer token must return 401.
    for headers in (
        {},
        {"Authorization": f"Basic {STRONG_TOKEN}"},
        {"Authorization": "Bearer "},
        {"Authorization": f"Bearer {OTHER_TOKEN}"},
    ):
        resp = client.get("/v1/skills", params={"tenant_id": "t1"}, headers=headers)
        assert resp.status_code == 401
        assert resp.headers.get("www-authenticate") == "Bearer"

    # Cancellation endpoint also requires the service token.
    cancel_unauth = client.delete(
        "/v1/executions/exec-1", headers={"x-trigix-tenant-id": "t1"}
    )
    assert cancel_unauth.status_code == 401

    # Valid Bearer token succeeds across skills, memory, and cancellation endpoints.
    auth = {"Authorization": f"Bearer {STRONG_TOKEN}"}
    assert client.get("/v1/skills", params={"tenant_id": "t1"}, headers=auth).status_code == 200
    assert (
        client.get(
            "/v1/memory/sessions/s1", params={"tenant_id": "t1"}, headers=auth
        ).status_code
        == 200
    )
    cancel_authed = client.delete(
        "/v1/executions/exec-missing",
        headers={**auth, "x-trigix-tenant-id": "t1"},
    )
    assert cancel_authed.status_code == 404


def test_production_mode_fails_closed_without_strong_token(monkeypatch):
    monkeypatch.setenv("AI_RUNTIME_ENV", "production")

    # Missing token fails startup validation and returns 503 on API routes.
    with pytest.raises(RuntimeError, match="AI_RUNTIME_AUTH_TOKEN"):
        validate_auth_config()

    client = TestClient(app)
    assert client.get("/healthz").status_code == 200
    resp = client.get("/v1/skills", params={"tenant_id": "t1"})
    assert resp.status_code == 503

    # Weak token (< 32 chars) also fails closed.
    monkeypatch.setenv("AI_RUNTIME_AUTH_TOKEN", "too-short")
    with pytest.raises(RuntimeError, match="AI_RUNTIME_AUTH_TOKEN"):
        validate_auth_config()
    resp_weak = client.get(
        "/v1/skills",
        params={"tenant_id": "t1"},
        headers={"Authorization": "Bearer too-short"},
    )
    assert resp_weak.status_code == 503

    # Strong token (>= 32 chars) passes validation and enforces Bearer auth.
    monkeypatch.setenv("AI_RUNTIME_AUTH_TOKEN", STRONG_TOKEN)
    validate_auth_config()
    assert client.get("/v1/skills", params={"tenant_id": "t1"}).status_code == 401
    assert (
        client.get(
            "/v1/skills",
            params={"tenant_id": "t1"},
            headers={"Authorization": f"Bearer {STRONG_TOKEN}"},
        ).status_code
        == 200
    )
