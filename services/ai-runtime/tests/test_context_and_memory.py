# Copyright © 2026 北京祺智科技有限公司. All rights reserved.
# https://www.qzso.com/ · managecode@gmail.com

"""Tests for context engineering (token budgeting, compaction, loop guard) and
tenant-isolated layered memory (Session Memory + Long-Term Memory)."""

from __future__ import annotations

import json

import httpx
import pytest

from app import main as ai_main
from app.agent.context import (
    ContextPolicy,
    bound_tool_output,
    compact_messages,
    estimate_tokens,
)
from app.agent.loop import LLMResponse, ToolCall, run_agent_loop
from app.agent.tools import Tool, build_tools
from app.memory.router import set_memory_store
from app.memory.store import InMemoryMemoryStore


class _ScriptedLLM:
    def __init__(self, responses: list[LLMResponse]) -> None:
        self._responses = list(responses)
        self.seen_systems: list[str] = []
        self.seen_messages: list[list[dict]] = []

    async def respond(self, system, messages, tool_schemas, on_text_delta=None):
        self.seen_systems.append(system)
        self.seen_messages.append(json.loads(json.dumps(messages)))
        return self._responses.pop(0)


def test_estimate_tokens_handles_ascii_and_cjk():
    assert estimate_tokens("") == 0
    en = estimate_tokens("hello world this is a test prompt")
    zh = estimate_tokens("这是一个用于测试上下文窗口预算的中文句子")
    assert en >= 5
    assert zh >= 10


def test_bound_tool_output_preserves_head_and_tail():
    raw = "A" * 500 + "MIDDLE" * 200 + "Z" * 500
    bounded = bound_tool_output(raw, max_chars=200)
    assert bounded.startswith("A" * 50)
    assert bounded.endswith("Z" * 50)
    assert "truncated" in bounded


def test_compact_messages_folds_old_tool_outputs_and_preserves_recent_turns():
    big_payload = "log-entry " * 400
    messages = [
        {"role": "user", "content": "Investigate incident #42"},
        {
            "role": "assistant",
            "content": [{"type": "tool_use", "id": "t1", "name": "fetch", "input": {"i": 1}}],
        },
        {
            "role": "user",
            "content": [{"type": "tool_result", "tool_use_id": "t1", "content": big_payload}],
        },
        {
            "role": "assistant",
            "content": [{"type": "tool_use", "id": "t2", "name": "fetch", "input": {"i": 2}}],
        },
        {
            "role": "user",
            "content": [{"type": "tool_result", "tool_use_id": "t2", "content": "recent-small-1"}],
        },
        {
            "role": "assistant",
            "content": [{"type": "tool_use", "id": "t3", "name": "fetch", "input": {"i": 3}}],
        },
        {
            "role": "user",
            "content": [{"type": "tool_result", "tool_use_id": "t3", "content": "recent-small-2"}],
        },
    ]

    compacted, did_compact = compact_messages(
        "sys", messages, max_context_tokens=300, keep_recent_turns=2
    )
    assert did_compact is True
    # Older turn t1 was folded while keeping its tool_use_id intact.
    old_block = compacted[2]["content"][0]
    assert old_block["tool_use_id"] == "t1"
    assert "[compacted tool_result" in old_block["content"]
    # Recent turns stay verbatim.
    assert compacted[-1]["content"][0]["content"] == "recent-small-2"


async def test_loop_guard_blocks_repeated_calls_and_stops_deadlock():
    calls = {"count": 0}

    async def _run(_args):
        calls["count"] += 1
        return "same-result"

    tool = Tool(
        name="probe",
        description="probe",
        input_schema={"type": "object", "properties": {"x": {"type": "integer"}}},
        run=_run,
    )
    repeated = LLMResponse(
        text=None,
        tool_calls=[ToolCall(id="c1", name="probe", input={"x": 1})],
        assistant_content=[{"type": "tool_use", "id": "c1", "name": "probe", "input": {"x": 1}}],
        usage={"input_tokens": 10, "output_tokens": 5},
    )
    llm = _ScriptedLLM([repeated, repeated, repeated, repeated, repeated])
    policy = ContextPolicy(max_repeat_tool_calls=2, max_deadlock_strikes=2)

    result = await run_agent_loop(
        llm, "sys", "loop forever", [tool], max_iterations=8, context_policy=policy
    )
    assert result.stop_reason == "loop_detected"
    # Executed twice (up to max_repeat_tool_calls=2); 3rd and 4th were blocked by LoopGuard.
    assert calls["count"] == 2
    assert "blocked" in result.steps[-1]["output"]


async def test_token_budget_circuit_breaker_stops_runaway_loop():
    tool = Tool(
        name="echo",
        description="echo",
        input_schema={"type": "object", "properties": {}},
        run=lambda _a: _async_val("ok"),
    )
    expensive_turn = LLMResponse(
        text=None,
        tool_calls=[ToolCall(id="c1", name="echo", input={})],
        assistant_content=[{"type": "tool_use", "id": "c1", "name": "echo", "input": {}}],
        usage={"input_tokens": 400, "output_tokens": 200},
    )
    llm = _ScriptedLLM([expensive_turn, expensive_turn])
    policy = ContextPolicy(max_total_tokens=500)

    result = await run_agent_loop(
        llm, "sys", "spend tokens", [tool], max_iterations=5, context_policy=policy
    )
    assert result.stop_reason == "token_budget_exceeded"
    assert len(result.steps) == 0
    assembled = json.loads(ai_main._assemble_output(result))
    assert assembled["_agent_stop_reason"] == "token_budget_exceeded"
    assert assembled["_agent_truncated"] is True


async def test_agent_loop_compacts_context_during_long_tool_run():
    async def _verbose(args):
        return f"chunk-{args.get('n')} " + ("payload " * 200)

    tool = Tool(
        name="dump",
        description="dump",
        input_schema={"type": "object", "properties": {"n": {"type": "integer"}}},
        run=_verbose,
    )
    turns = [
        LLMResponse(
            text=None,
            tool_calls=[ToolCall(id=f"c{i}", name="dump", input={"n": i})],
            assistant_content=[
                {"type": "tool_use", "id": f"c{i}", "name": "dump", "input": {"n": i}}
            ],
            usage={"input_tokens": 20, "output_tokens": 10},
        )
        for i in range(1, 5)
    ] + [LLMResponse(text="final synthesis", tool_calls=[], assistant_content=[], usage={})]

    llm = _ScriptedLLM(turns)
    policy = ContextPolicy(max_context_tokens=350, max_tool_output_chars=1_200, keep_recent_turns=1)
    result = await run_agent_loop(
        llm, "sys", "analyze logs", [tool], max_iterations=6, context_policy=policy
    )
    assert result.output == "final synthesis"
    assert result.stop_reason == "end_turn"
    assert result.compactions >= 1


async def test_memory_store_session_rolling_summary_and_tenant_isolation():
    store = InMemoryMemoryStore()

    with pytest.raises(ValueError):
        await store.get_session("", "s1")

    state = await store.append_session_messages(
        "tenant-a",
        "sess-1",
        [
            ("user", "First question about billing"),
            ("assistant", "Billing is monthly"),
            ("user", "Second question about SSO"),
            ("assistant", "We support OIDC and SAML"),
            ("user", "Third question about SLA"),
            ("assistant", "99.9% uptime"),
        ],
        max_messages=4,
    )
    assert len(state.messages) == 4
    assert "First question about billing" in state.summary

    # Tenant B must never observe Tenant A's session.
    other = await store.get_session("tenant-b", "sess-1")
    assert other.messages == []
    assert other.summary == ""


async def test_memory_store_long_term_upsert_search_and_isolation():
    store = InMemoryMemoryStore()

    first = await store.put_long_term(
        "tenant-a",
        "Customer prefers concise Chinese summaries with bullet points.",
        namespace="prefs",
        key="summary-style",
        importance=0.9,
    )
    updated = await store.put_long_term(
        "tenant-a",
        "Customer prefers concise Chinese executive summaries with action items.",
        namespace="prefs",
        key="summary-style",
        importance=0.95,
    )
    assert first.id == updated.id

    await store.put_long_term(
        "tenant-b",
        "Tenant B secret preference: executive summaries.",
        namespace="prefs",
        key="summary-style",
    )

    hits_a = await store.search_long_term("tenant-a", "Chinese executive summaries", namespace="prefs")
    assert len(hits_a) == 1
    assert hits_a[0].tenant_id == "tenant-a"
    assert "action items" in hits_a[0].content

    assert await store.delete_long_term("tenant-b", updated.id) is False
    assert await store.delete_long_term("tenant-a", updated.id) is True


async def test_memory_http_api_and_agent_end_to_end_recall(monkeypatch):
    mem_store = InMemoryMemoryStore()
    set_memory_store(mem_store)
    try:
        transport = httpx.ASGITransport(app=ai_main.app)
        async with httpx.AsyncClient(transport=transport, base_url="http://test") as client:
            # Save a long-term memory via HTTP API
            put_resp = await client.post(
                "/v1/memory/long-term",
                json={
                    "tenant_id": "tenant-mem",
                    "namespace": "ops",
                    "key": "deploy-window",
                    "content": "Production deployments are only allowed on Tuesdays 02:00 UTC.",
                    "importance": 0.9,
                },
            )
            assert put_resp.status_code == 200

            # Seed another tenant's memory that must NOT leak
            await client.post(
                "/v1/memory/long-term",
                json={
                    "tenant_id": "tenant-other",
                    "namespace": "ops",
                    "key": "deploy-window",
                    "content": "LEAKED OTHER TENANT DEPLOY WINDOW",
                },
            )

            # Turn 1: Agent recalls long-term memory, writes a new memory via tool,
            # and persists turn into Session Memory.
            llm_turn1 = _ScriptedLLM(
                [
                    LLMResponse(
                        text=None,
                        tool_calls=[
                            ToolCall(
                                id="m1",
                                name="memory_write",
                                input={
                                    "key": "oncall",
                                    "content": "Primary oncall is Alice.",
                                    "importance": 0.8,
                                },
                            )
                        ],
                        assistant_content=[
                            {
                                "type": "tool_use",
                                "id": "m1",
                                "name": "memory_write",
                                "input": {
                                    "key": "oncall",
                                    "content": "Primary oncall is Alice.",
                                    "importance": 0.8,
                                },
                            }
                        ],
                        usage={"input_tokens": 50, "output_tokens": 20},
                    ),
                    LLMResponse(
                        text="Noted: Tuesday 02:00 UTC window and Alice oncall.",
                        tool_calls=[],
                        assistant_content=[],
                        usage={"input_tokens": 60, "output_tokens": 15},
                    ),
                ]
            )
            monkeypatch.setattr(ai_main, "_build_llm", lambda *_a, **_kw: llm_turn1)

            resp1 = await client.post(
                "/v1/nodes/agent",
                json={
                    "tenant_id": "tenant-mem",
                    "execution_id": "exec-mem-1",
                    "node_id": "agent-1",
                    "node_config": {
                        "system_prompt": "You are an ops assistant.",
                        "prompt_template": "When can we deploy?",
                        "tools": ["memory"],
                        "memory_namespace": "ops",
                        "session_id": "ops-chat-1",
                    },
                    "input_json": "{}",
                },
            )
            assert resp1.status_code == 200
            assert "<recalled_memory>" in llm_turn1.seen_systems[0]
            assert "Tuesdays 02:00 UTC" in llm_turn1.seen_systems[0]
            assert "LEAKED OTHER TENANT" not in llm_turn1.seen_systems[0]

            # Turn 2 on the same session_id receives Turn 1 history automatically!
            llm_turn2 = _ScriptedLLM(
                [
                    LLMResponse(
                        text="Alice is primary oncall.",
                        tool_calls=[],
                        assistant_content=[],
                        usage={"input_tokens": 40, "output_tokens": 10},
                    )
                ]
            )
            monkeypatch.setattr(ai_main, "_build_llm", lambda *_a, **_kw: llm_turn2)

            resp2 = await client.post(
                "/v1/nodes/agent",
                json={
                    "tenant_id": "tenant-mem",
                    "execution_id": "exec-mem-2",
                    "node_id": "agent-1",
                    "node_config": {
                        "system_prompt": "You are an ops assistant.",
                        "prompt_template": "Who is oncall?",
                        "tools": ["memory"],
                        "memory_namespace": "ops",
                        "session_id": "ops-chat-1",
                    },
                    "input_json": "{}",
                },
            )
            assert resp2.status_code == 200
            # History from Turn 1 (user + assistant) precedes Turn 2's user prompt.
            turn2_msgs = llm_turn2.seen_messages[0]
            assert len(turn2_msgs) == 3
            assert turn2_msgs[0] == {"role": "user", "content": "When can we deploy?"}
            assert turn2_msgs[1]["role"] == "assistant"
            assert turn2_msgs[2] == {"role": "user", "content": "Who is oncall?"}
            # And the fact saved via memory_write in Turn 1 is recalled in Turn 2!
            assert "Primary oncall is Alice." in llm_turn2.seen_systems[0]

            # Verify Session API reflects both turns
            sess_resp = await client.get(
                "/v1/memory/sessions/ops-chat-1", params={"tenant_id": "tenant-mem"}
            )
            assert sess_resp.status_code == 200
            assert len(sess_resp.json()["messages"]) == 4
    finally:
        set_memory_store(None)


async def test_memory_tools_fail_closed_without_tenant():
    store = InMemoryMemoryStore()
    tools = build_tools(["memory"], tenant_id="", memory_store=store, memory_namespace="ops")
    by_name = {t.name: t for t in tools}
    assert "error:" in await by_name["memory_search"].run({"query": "anything"})
    assert "error:" in await by_name["memory_write"].run({"content": "secret"})


async def _async_val(val: str) -> str:
    return val
