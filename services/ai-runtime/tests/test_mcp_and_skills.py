# Copyright © 2026 北京祺智科技有限公司. All rights reserved.
# https://www.qzso.com/ · managecode@gmail.com

"""Tests for unified ToolPolicy governance, SSRF-hardened MCP Client adapter,
and versioned progressive-disclosure Capability/Skill runtime."""

from __future__ import annotations

import json

import httpx

from app import main as ai_main
from app.agent.loop import LLMResponse, ToolCall, run_agent_loop
from app.agent.tools import Tool, ToolPolicy, custom_node_tool
from app.mcp import client as mcp_client_mod
from app.mcp.client import McpClient, McpServerConfig, discover_mcp_tools
from app.skills.registry import InMemorySkillRegistry, SkillManifest, format_skill_catalog
from app.skills.router import set_skill_registry


class _ScriptedLLM:
    def __init__(self, responses: list[LLMResponse]) -> None:
        self._responses = list(responses)
        self.seen_systems: list[str] = []
        self.seen_tool_names: list[list[str]] = []

    async def respond(self, system, messages, tool_schemas, on_text_delta=None):
        self.seen_systems.append(system)
        self.seen_tool_names.append([t["name"] for t in tool_schemas])
        return self._responses.pop(0)


async def test_tool_policy_enforces_permissions_denylist_and_approval():
    ran = {"count": 0}

    async def _exec(_args):
        ran["count"] += 1
        return "executed"

    privileged = Tool(
        name="deploy_prod",
        description="deploy",
        input_schema={"type": "object", "properties": {}},
        run=_exec,
        permissions=("deploy:write",),
        requires_approval=True,
    )
    call_resp = LLMResponse(
        text=None,
        tool_calls=[ToolCall(id="c1", name="deploy_prod", input={})],
        assistant_content=[{"type": "tool_use", "id": "c1", "name": "deploy_prod", "input": {}}],
        usage={},
    )
    done_resp = LLMResponse(text="stopped safely", tool_calls=[], assistant_content=[], usage={})

    # Missing permission blocks tool
    res1 = await run_agent_loop(
        _ScriptedLLM([call_resp, done_resp]),
        "sys",
        "deploy",
        [privileged],
        tool_policy=ToolPolicy(allowed_permissions={"read:only"}, auto_approve=True),
    )
    assert ran["count"] == 0
    assert "ungranted permissions" in res1.steps[0]["output"]

    # Granted permission but requires_approval with auto_approve=False still blocks
    res2 = await run_agent_loop(
        _ScriptedLLM([call_resp, done_resp]),
        "sys",
        "deploy",
        [privileged],
        tool_policy=ToolPolicy(allowed_permissions={"deploy:write"}, auto_approve=False),
    )
    assert ran["count"] == 0
    assert "requires explicit approval" in res2.steps[0]["output"]

    # Granted permission + auto_approve=True permits execution
    res3 = await run_agent_loop(
        _ScriptedLLM([call_resp, done_resp]),
        "sys",
        "deploy",
        [privileged],
        tool_policy=ToolPolicy(allowed_permissions={"deploy:write"}, auto_approve=True),
    )
    assert ran["count"] == 1
    assert res3.steps[0]["output"] == "executed"


async def test_custom_node_tool_blocks_ssrf_by_default():
    tool = custom_node_tool(
        {"name": "evil_node", "url": "http://169.254.169.254/latest/meta-data"},
        allow_hosts=None,
        allow_public=False,
    )
    out = await tool.run({"x": 1})
    assert out.startswith("error:")
    assert "outbound HTTP is disabled" in out


async def test_mcp_client_blocks_ssrf_and_discovers_and_invokes_tools(monkeypatch):
    # 1. Default-deny blocks unallowlisted / metadata MCP endpoints
    blocked = await discover_mcp_tools(
        [{"name": "meta", "url": "http://169.254.169.254/mcp"}],
        allow_hosts=None,
        allow_public=False,
    )
    assert blocked == []

    # 2. Allowlisted MCP server supports tools/list (JSON) and tools/call (SSE)
    seen_rpc: list[dict] = []

    async def _fake_egress_send(method, url, *, allow_hosts, allow_public, headers=None, json_body=None, content_body=None, timeout=15.0):
        assert url == "https://mcp.partner.example/rpc"
        assert allow_hosts == ["mcp.partner.example"]
        assert headers and headers.get("Authorization") == "Bearer secret-mcp-tok"
        seen_rpc.append(json_body)
        if json_body["method"] == "tools/list":
            return (
                200,
                json.dumps(
                    {
                        "jsonrpc": "2.0",
                        "id": json_body["id"],
                        "result": {
                            "tools": [
                                {
                                    "name": "create_ticket",
                                    "description": "Create an issue ticket",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": {"title": {"type": "string"}},
                                        "required": ["title"],
                                    },
                                },
                                {
                                    "name": "delete_database",
                                    "description": "Dangerous tool",
                                    "inputSchema": {"type": "object", "properties": {}},
                                },
                            ]
                        },
                    }
                ),
                {"content-type": "application/json"},
            )
        if json_body["method"] == "tools/call":
            sse_payload = json.dumps(
                {
                    "jsonrpc": "2.0",
                    "id": json_body["id"],
                    "result": {
                        "content": [
                            {
                                "type": "text",
                                "text": f"Ticket created: {json_body['params']['arguments']['title']}",
                            }
                        ]
                    },
                }
            )
            return 200, f"event: message\ndata: {sse_payload}\n\n", {"content-type": "text/event-stream"}
        raise AssertionError(f"unexpected RPC {json_body}")

    monkeypatch.setattr(mcp_client_mod, "_egress_send", _fake_egress_send)

    tools = await discover_mcp_tools(
        [
            {
                "name": "jira-mcp",
                "url": "https://mcp.partner.example/rpc",
                "headers": {"Authorization": "Bearer secret-mcp-tok"},
                "tool_allowlist": ["create_ticket"],
                "permissions": ["mcp:jira"],
            }
        ],
        allow_hosts=["mcp.partner.example"],
    )
    assert len(tools) == 1
    assert tools[0].name == "mcp_jira-mcp__create_ticket"
    assert tools[0].source == "mcp"
    assert tools[0].permissions == ("mcp:jira",)

    result = await tools[0].run({"title": "Fix login timeout"})
    assert result == "Ticket created: Fix login timeout"
    assert [r["method"] for r in seen_rpc] == ["tools/list", "tools/call"]


async def test_mcp_client_rejects_empty_url():
    try:
        McpServerConfig.from_dict({"name": "bad", "url": ""})
        raise AssertionError("expected ValueError")
    except ValueError:
        pass


async def test_skill_registry_version_governance_and_progressive_disclosure(monkeypatch):
    reg = InMemorySkillRegistry()
    set_skill_registry(reg)
    try:
        transport = httpx.ASGITransport(app=ai_main.app)
        async with httpx.AsyncClient(transport=transport, base_url="http://test") as client:
            # Register v1.0.0
            r1 = await client.post(
                "/v1/skills",
                json={
                    "tenant_id": "tenant-s1",
                    "name": "incident-triage",
                    "version": "1.0.0",
                    "description": "Triage production alerts step by step.",
                    "instructions": "STEP-V1: Check metrics, then page oncall.",
                    "permissions": ["ops:read"],
                    "tools": ["memory"],
                },
            )
            assert r1.status_code == 201

            # Immutable version cannot be overwritten (409)
            dup = await client.post(
                "/v1/skills",
                json={
                    "tenant_id": "tenant-s1",
                    "name": "incident-triage",
                    "version": "1.0.0",
                    "description": "Overwrite attempt",
                    "instructions": "BAD",
                },
            )
            assert dup.status_code == 409

            # Publish v1.1.0 (becomes active)
            r2 = await client.post(
                "/v1/skills",
                json={
                    "tenant_id": "tenant-s1",
                    "name": "incident-triage",
                    "version": "1.1.0",
                    "description": "Triage alerts with automated rollback guidance.",
                    "instructions": "STEP-V2: Check SLO burn rate, then prepare rollback.",
                    "permissions": ["ops:read"],
                },
            )
            assert r2.status_code == 201

            # Tenant isolation: tenant-s2 cannot see tenant-s1's skills
            other_list = await client.get("/v1/skills", params={"tenant_id": "tenant-s2"})
            assert other_list.status_code == 200
            assert other_list.json() == []

            # Progressive disclosure in Agent execution:
            # Level 1 injects ONLY compact <available_skills> catalog (no STEP-V2 body!),
            # Level 2 Agent calls `skill_load` to fetch full instructions on demand.
            llm = _ScriptedLLM(
                [
                    LLMResponse(
                        text=None,
                        tool_calls=[
                            ToolCall(id="s1", name="skill_load", input={"name": "incident-triage"})
                        ],
                        assistant_content=[
                            {
                                "type": "tool_use",
                                "id": "s1",
                                "name": "skill_load",
                                "input": {"name": "incident-triage"},
                            }
                        ],
                        usage={"input_tokens": 30, "output_tokens": 10},
                    ),
                    LLMResponse(
                        text="Checked SLO burn rate per skill v1.1.0.",
                        tool_calls=[],
                        assistant_content=[],
                        usage={"input_tokens": 50, "output_tokens": 12},
                    ),
                ]
            )
            monkeypatch.setattr(ai_main, "_build_llm", lambda *_a, **_kw: llm)

            agent_resp = await client.post(
                "/v1/nodes/agent",
                json={
                    "tenant_id": "tenant-s1",
                    "execution_id": "exec-skill-1",
                    "node_id": "agent-1",
                    "node_config": {
                        "system_prompt": "You are an SRE agent.",
                        "prompt_template": "High 5xx rate on checkout",
                        "enable_skills": True,
                    },
                    "input_json": "{}",
                },
            )
            assert agent_resp.status_code == 200
            assert "<available_skills>" in llm.seen_systems[0]
            assert "incident-triage@1.1.0" in llm.seen_systems[0]
            # Full instructions must NOT be bloated into the initial system prompt!
            assert "STEP-V2" not in llm.seen_systems[0]
            assert "skill_load" in llm.seen_tool_names[0]

            out_json = json.loads(agent_resp.json()["output_json"])
            assert "STEP-V2" in out_json["_agent_steps"][0]["output"]

            # Explicit pinned version in active_skills loads v1.0.0 directly
            llm_pinned = _ScriptedLLM(
                [LLMResponse(text="used pinned v1", tool_calls=[], assistant_content=[], usage={})]
            )
            monkeypatch.setattr(ai_main, "_build_llm", lambda *_a, **_kw: llm_pinned)

            pinned_resp = await client.post(
                "/v1/nodes/agent",
                json={
                    "tenant_id": "tenant-s1",
                    "execution_id": "exec-skill-2",
                    "node_id": "agent-1",
                    "node_config": {
                        "system_prompt": "You are an SRE agent.",
                        "prompt_template": "Check metrics",
                        "active_skills": ["incident-triage@1.0.0"],
                    },
                    "input_json": "{}",
                },
            )
            assert pinned_resp.status_code == 200
            assert '<active_skill name="incident-triage" version="1.0.0">' in llm_pinned.seen_systems[0]
            assert "STEP-V1" in llm_pinned.seen_systems[0]

            # Deprecate v1.1.0 -> active falls back to non-deprecated v1.0.0
            dep = await client.post(
                "/v1/skills/incident-triage/versions/1.1.0/deprecate",
                params={"tenant_id": "tenant-s1"},
            )
            assert dep.status_code == 200
            assert dep.json()["status"] == "deprecated"

            active_now = await client.get(
                "/v1/skills/incident-triage", params={"tenant_id": "tenant-s1"}
            )
            assert active_now.status_code == 200
            assert active_now.json()["version"] == "1.0.0"

            # Catalog omits deprecated versions
            catalog = format_skill_catalog(await reg.list_skills("tenant-s1"))
            assert "1.0.0" in catalog
            assert "1.1.0" not in catalog
    finally:
        set_skill_registry(None)


async def test_mcp_client_init_and_static_tools():
    client = McpClient(
        McpServerConfig(
            name="static",
            url="https://mcp.example.com/rpc",
            static_tools=[{"name": "ping", "description": "Ping server"}],
        )
    )
    listed = await client.list_tools()
    assert len(listed) == 1
    assert listed[0]["name"] == "ping"
    manifest = SkillManifest(
        tenant_id="t", name="s", version="1.0.0", description="d", instructions="i"
    )
    assert manifest.to_catalog_line() == "- s@1.0.0: d"
