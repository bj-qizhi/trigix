# Copyright © 2026 北京祺智科技有限公司. All rights reserved.
# https://www.qzso.com/ · managecode@gmail.com

"""Drive the agent loop with a scripted fake LLM — no Anthropic key required."""

import asyncio
import time
from types import SimpleNamespace

import pytest

from app.agent.loop import (
    AnthropicLLM,
    LLMResponse,
    OpenAICompatLLM,
    ToolCall,
    _call_with_retries,
    _is_transient,
    run_agent_loop,
)
from app.agent.tools import Tool, build_tools


class FakeLLM:
    def __init__(self, scripted: list[LLMResponse]) -> None:
        self._scripted = scripted
        self.calls: list[list] = []

    async def respond(self, system, messages, tool_schemas, on_text_delta=None):
        self.calls.append(list(messages))
        resp = self._scripted.pop(0)
        # Mirror production: when a final answer is produced, surface its text
        # through the delta callback so streaming tests can observe it.
        if on_text_delta is not None and resp.text:
            on_text_delta(resp.text)
        return resp


def _tool_use(call_id, name, inp):
    return LLMResponse(
        text=None,
        tool_calls=[ToolCall(id=call_id, name=name, input=inp)],
        assistant_content=[{"type": "tool_use", "id": call_id, "name": name, "input": inp}],
    )


def _final(text):
    return LLMResponse(text=text, tool_calls=[], assistant_content=[{"type": "text", "text": text}])


async def test_loop_executes_tool_then_finishes():
    tools = build_tools(["calculator"])
    llm = FakeLLM([_tool_use("t1", "calculator", {"expression": "6 * 7"}), _final("The answer is 42")])

    result = await run_agent_loop(llm, "sys", "what is 6*7?", tools, max_iterations=5)

    assert result.output == "The answer is 42"
    assert len(result.steps) == 1
    assert result.steps[0]["tool"] == "calculator"
    assert result.steps[0]["output"] == "42"
    # The model's 2nd turn must have been fed the tool_result.
    last_msg = llm.calls[1][-1]
    assert last_msg["role"] == "user"
    assert last_msg["content"][0]["type"] == "tool_result"
    assert last_msg["content"][0]["content"] == "42"


async def test_loop_with_no_tools_is_single_shot():
    llm = FakeLLM([_final("hello")])
    result = await run_agent_loop(llm, "sys", "hi", tools=[], max_iterations=5)
    assert result.output == "hello"
    assert result.steps == []
    assert len(llm.calls) == 1


class _FakeStreamClient:
    """Minimal stand-in for an OpenAI client whose chat.completions.create
    returns an iterator of streaming chunks."""

    def __init__(self, chunks):
        self._chunks = chunks
        self.chat = SimpleNamespace(
            completions=SimpleNamespace(create=self._create)
        )

    def _create(self, **kwargs):
        assert kwargs.get("stream") is True
        return iter(self._chunks)


def _sse_chunk(content=None, tool=None, usage=None):
    delta = SimpleNamespace(content=content, tool_calls=None)
    if tool is not None:
        idx, tid, name, args = tool
        delta.tool_calls = [
            SimpleNamespace(index=idx, id=tid, function=SimpleNamespace(name=name, arguments=args))
        ]
    choices = [SimpleNamespace(delta=delta)] if (content is not None or tool is not None) else []
    u = SimpleNamespace(prompt_tokens=usage[0], completion_tokens=usage[1]) if usage else None
    return SimpleNamespace(choices=choices, usage=u)


async def test_openai_streaming_accumulates_text_and_usage():
    client = _FakeStreamClient([
        _sse_chunk(content="Hel"),
        _sse_chunk(content="lo"),
        _sse_chunk(usage=(10, 5)),
    ])
    deltas: list[str] = []
    resp = await OpenAICompatLLM(client, "m", 100).respond(
        "sys", [{"role": "user", "content": "hi"}], [], on_text_delta=deltas.append
    )
    assert resp.text == "Hello"
    assert "".join(deltas) == "Hello"
    assert resp.tool_calls == []
    assert resp.usage == {"input_tokens": 10, "output_tokens": 5}


async def test_openai_streaming_reassembles_split_tool_call():
    # id + name arrive first; the JSON arguments stream in fragments.
    client = _FakeStreamClient([
        _sse_chunk(tool=(0, "call_1", "add", '{"a":')),
        _sse_chunk(tool=(0, None, None, ' 1, "b": 2}')),
    ])
    resp = await OpenAICompatLLM(client, "m", 100).respond(
        "sys",
        [{"role": "user", "content": "x"}],
        [{"name": "add", "description": "", "input_schema": {}}],
        on_text_delta=lambda _t: None,
    )
    assert resp.text is None
    assert len(resp.tool_calls) == 1
    call = resp.tool_calls[0]
    assert (call.id, call.name, call.input) == ("call_1", "add", {"a": 1, "b": 2})


async def test_on_text_delta_streams_answer_text():
    # The delta callback threads from run_agent_loop through respond; the final
    # answer text must surface through it (and still be the loop's output).
    deltas: list[str] = []
    llm = FakeLLM([_tool_use("t1", "calculator", {"expression": "1+1"}), _final("it is 2")])
    result = await run_agent_loop(
        llm, "sys", "1+1?", build_tools(["calculator"]), max_iterations=5,
        on_text_delta=deltas.append,
    )
    assert result.output == "it is 2"
    assert "".join(deltas) == "it is 2"


async def test_unknown_tool_is_reported_back():
    llm = FakeLLM([_tool_use("t1", "ghost", {}), _final("done")])
    result = await run_agent_loop(llm, "sys", "x", tools=build_tools(["calculator"]), max_iterations=5)
    assert result.output == "done"
    assert "unknown tool" in result.steps[0]["output"]


async def test_tool_error_is_fed_back_not_raised():
    llm = FakeLLM([_tool_use("t1", "calculator", {"expression": "1 + "}), _final("recovered")])
    result = await run_agent_loop(llm, "sys", "x", tools=build_tools(["calculator"]), max_iterations=5)
    assert result.output == "recovered"
    assert result.steps[0]["output"].startswith("error:")


async def test_loop_stops_at_max_iterations():
    # Always asks for a tool → never finishes.
    scripted = [_tool_use(f"t{i}", "calculator", {"expression": "1+1"}) for i in range(10)]
    llm = FakeLLM(scripted)
    result = await run_agent_loop(llm, "sys", "x", tools=build_tools(["calculator"]), max_iterations=3)
    assert "maximum number of steps" in result.output
    assert len(result.steps) == 3


def _slow_tool(name: str, delay: float) -> Tool:
    async def run(args: dict) -> str:
        await asyncio.sleep(delay)
        return f"{name}-done"

    return Tool(name=name, description="", input_schema={"type": "object"}, run=run)


async def test_multiple_tools_in_a_turn_run_concurrently():
    # One turn requesting two slow tools; gather should overlap them, so wall
    # time is ~max(delays), not the sum, and results stay aligned in order.
    delay = 0.15
    two_calls = LLMResponse(
        text=None,
        tool_calls=[
            ToolCall(id="a", name="slow_a", input={}),
            ToolCall(id="b", name="slow_b", input={}),
        ],
        assistant_content=[
            {"type": "tool_use", "id": "a", "name": "slow_a", "input": {}},
            {"type": "tool_use", "id": "b", "name": "slow_b", "input": {}},
        ],
    )
    llm = FakeLLM([two_calls, _final("ok")])
    tools = [_slow_tool("slow_a", delay), _slow_tool("slow_b", delay)]

    start = time.perf_counter()
    result = await run_agent_loop(llm, "sys", "x", tools, max_iterations=5)
    elapsed = time.perf_counter() - start

    assert elapsed < delay * 1.8  # concurrent, not 2*delay
    assert [s["tool"] for s in result.steps] == ["slow_a", "slow_b"]
    assert [s["output"] for s in result.steps] == ["slow_a-done", "slow_b-done"]


# ── Retry / backoff ─────────────────────────────────────────────────────────


class _StatusError(Exception):
    def __init__(self, status_code: int) -> None:
        super().__init__(f"http {status_code}")
        self.status_code = status_code


def test_is_transient_classifies_by_status_and_name():
    assert _is_transient(_StatusError(429)) is True
    assert _is_transient(_StatusError(503)) is True
    assert _is_transient(_StatusError(400)) is False
    assert _is_transient(_StatusError(401)) is False
    assert _is_transient(type("APITimeoutError", (Exception,), {})()) is True
    assert _is_transient(type("APIConnectionError", (Exception,), {})()) is True
    assert _is_transient(ValueError("bad input")) is False


async def test_retry_succeeds_after_transient_errors():
    calls = {"n": 0}

    def fn():
        calls["n"] += 1
        if calls["n"] < 3:
            raise _StatusError(429)
        return "ok"

    out = await _call_with_retries(fn, max_attempts=3, base_delay=0.0)
    assert out == "ok"
    assert calls["n"] == 3


async def test_retry_gives_up_after_max_attempts():
    calls = {"n": 0}

    def fn():
        calls["n"] += 1
        raise _StatusError(503)

    with pytest.raises(_StatusError):
        await _call_with_retries(fn, max_attempts=3, base_delay=0.0)
    assert calls["n"] == 3


async def test_retry_does_not_retry_non_transient():
    calls = {"n": 0}

    def fn():
        calls["n"] += 1
        raise _StatusError(400)

    with pytest.raises(_StatusError):
        await _call_with_retries(fn, max_attempts=3, base_delay=0.0)
    assert calls["n"] == 1


# ── Prompt caching (Anthropic) ──────────────────────────────────────────────


class _FakeMsg:
    def __init__(self):
        self.content = [type("B", (), {"type": "text", "text": "hi"})()]
        self.stop_reason = "end_turn"
        self.usage = type("U", (), {"input_tokens": 1, "output_tokens": 1})()


class _FakeAnthropic:
    def __init__(self):
        self.captured = {}

        class _Messages:
            def create(_self, **kwargs):
                self.captured = kwargs
                return _FakeMsg()

        self.messages = _Messages()


async def test_anthropic_marks_static_prefix_for_caching():
    client = _FakeAnthropic()
    llm = AnthropicLLM(client, "claude-sonnet-4-6", 256)
    tools = [{"name": "calculator", "description": "", "input_schema": {}}]

    await llm.respond("you are helpful", [{"role": "user", "content": "hi"}], tools)

    system = client.captured["system"]
    assert system[0]["cache_control"] == {"type": "ephemeral"}
    assert system[0]["text"] == "you are helpful"
    # Tools precede system, so the system breakpoint already caches them; the
    # tool list itself is passed through unmarked.
    assert "cache_control" not in client.captured["tools"][0]


async def test_anthropic_caches_tools_when_no_system():
    client = _FakeAnthropic()
    llm = AnthropicLLM(client, "claude-sonnet-4-6", 256)
    tools = [{"name": "calculator", "description": "", "input_schema": {}}]

    await llm.respond("", [{"role": "user", "content": "hi"}], tools)

    assert "system" not in client.captured
    assert client.captured["tools"][-1]["cache_control"] == {"type": "ephemeral"}


async def test_cancelled_agent_loop_still_runs_tool_cleanup():
    started = asyncio.Event()
    cleaned = {"done": False}

    class _SlowLLM:
        async def respond(self, system, messages, tool_schemas, on_text_delta=None):
            started.set()
            await asyncio.sleep(30)
            return LLMResponse(text="never", tool_calls=[], assistant_content=[])

    async def _cleanup():
        cleaned["done"] = True

    tool = Tool(
        name="browser",
        description="fake",
        input_schema={"type": "object", "properties": {}},
        run=lambda _inp: asyncio.sleep(0, result="ok"),
        cleanup=_cleanup,
    )

    task = asyncio.create_task(
        run_agent_loop(_SlowLLM(), "sys", "hi", [tool], max_iterations=2)
    )
    await started.wait()
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task

    assert cleaned["done"] is True


async def test_cancel_endpoint_cancels_active_agent_task_and_runs_cleanup(monkeypatch):
    import httpx
    from app import main as ai_main

    started = asyncio.Event()
    cleaned = {"done": False}

    class _SlowLLM:
        async def respond(self, system, messages, tool_schemas, on_text_delta=None):
            started.set()
            await asyncio.sleep(30)
            return LLMResponse(text="never", tool_calls=[], assistant_content=[])

    async def _cleanup():
        cleaned["done"] = True

    async def _fake_prepare(_req):
        tool = Tool(
            name="browser",
            description="fake",
            input_schema={"type": "object", "properties": {}},
            run=lambda _inp: asyncio.sleep(0, result="ok"),
            cleanup=_cleanup,
        )
        return _SlowLLM(), "sys", "hi", [tool], 2

    monkeypatch.setattr(ai_main, "_prepare_agent", _fake_prepare)

    transport = httpx.ASGITransport(app=ai_main.app)
    async with httpx.AsyncClient(transport=transport, base_url="http://test") as client:
        req_task = asyncio.create_task(
            client.post(
                "/v1/nodes/agent",
                json={
                    "tenant_id": "tenant-cancel",
                    "execution_id": "exec-ai-cancel-1",
                    "node_id": "agent-1",
                    "node_config": {},
                    "input_json": "{}",
                },
            )
        )
        await started.wait()

        # Missing tenant header fails closed
        unauth = await client.delete("/v1/executions/exec-ai-cancel-1")
        assert unauth.status_code == 401

        # Wrong tenant cannot cancel
        wrong_tenant = await client.delete(
            "/v1/executions/exec-ai-cancel-1",
            headers={"x-trigix-tenant-id": "tenant-other"},
        )
        assert wrong_tenant.status_code == 404

        # Matching tenant cancels active execution
        cancelled = await client.delete(
            "/v1/executions/exec-ai-cancel-1",
            headers={"x-trigix-tenant-id": "tenant-cancel"},
        )
        assert cancelled.status_code == 204

        agent_resp = await req_task
        assert agent_resp.status_code == 409
        assert cleaned["done"] is True
        assert ("tenant-cancel", "exec-ai-cancel-1") not in ai_main._active_execution_tasks


async def test_openai_malformed_tool_json_feeds_error_back_instead_of_running_tool():
    tool_invocations = {"count": 0}

    async def _run_tool(inp):
        tool_invocations["count"] += 1
        return f"ran:{inp}"

    tool = Tool(
        name="calculator",
        description="calc",
        input_schema={"type": "object", "properties": {"expression": {"type": "string"}}},
        run=_run_tool,
    )

    class _FakeCompletions:
        def __init__(self):
            self.calls = 0

        def create(self, **kwargs):
            self.calls += 1
            if self.calls == 1:
                tc = SimpleNamespace(
                    id="call_bad_1",
                    function=SimpleNamespace(name="calculator", arguments="{not-valid-json"),
                )
                msg = SimpleNamespace(content="", tool_calls=[tc])
            else:
                # Verify the tool error was fed back to the model
                tool_msgs = [m for m in kwargs["messages"] if m.get("role") == "tool"]
                assert tool_msgs and "invalid JSON arguments" in tool_msgs[-1]["content"]
                msg = SimpleNamespace(content="fixed answer", tool_calls=[])
            return SimpleNamespace(
                choices=[SimpleNamespace(message=msg)],
                usage=SimpleNamespace(prompt_tokens=5, completion_tokens=3),
            )

    fake_client = SimpleNamespace(chat=SimpleNamespace(completions=_FakeCompletions()))
    llm = OpenAICompatLLM(fake_client, "gpt-4o", 256)

    result = await run_agent_loop(llm, "sys", "compute", [tool], max_iterations=3)
    assert result.output == "fixed answer"
    assert result.stop_reason == "end_turn"
    assert tool_invocations["count"] == 0, "tool must not execute with silently coerced {}"
    assert "invalid JSON arguments" in result.steps[0]["output"]


async def test_max_iterations_sets_structured_stop_reason_and_truncated_flag():
    import json
    from app.main import _assemble_output

    loop_call = LLMResponse(
        text=None,
        tool_calls=[ToolCall(id="c1", name="calculator", input={"expression": "1+1"})],
        assistant_content=[
            {"type": "tool_use", "id": "c1", "name": "calculator", "input": {"expression": "1+1"}}
        ],
        usage={"input_tokens": 1, "output_tokens": 1},
    )
    llm = FakeLLM([loop_call, loop_call])
    tools = build_tools(["calculator"])

    result = await run_agent_loop(llm, "sys", "loop", tools, max_iterations=2)
    assert result.stop_reason == "max_iterations"
    assembled = json.loads(_assemble_output(result))
    assert assembled["_agent_stop_reason"] == "max_iterations"
    assert assembled["_agent_truncated"] is True
