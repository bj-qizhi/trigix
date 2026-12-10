# Copyright © 2026 北京祺智科技有限公司. All rights reserved.
# https://www.qzso.com/ · managecode@gmail.com

"""The agent tool-use loop.

The LLM is behind the `LLM` protocol so the loop can be driven by a real
Anthropic model in production and by a scripted fake model in tests — the loop
logic (tool dispatch, result feedback, iteration, termination) is exercised
without any API key.
"""

from __future__ import annotations

import asyncio
import json
import random
from dataclasses import dataclass, field
from typing import Any, Callable, Protocol

from .context import ContextPolicy, LoopGuard, bound_tool_output, compact_messages
from .tools import Tool, ToolPolicy

# Transient LLM API failures worth retrying. Both the Anthropic and OpenAI SDKs
# expose the HTTP code on `.status_code`; connection/timeout errors carry none.
_RETRYABLE_STATUS = frozenset({408, 409, 429, 500, 502, 503, 504, 529})


def _is_transient(exc: Exception) -> bool:
    status = getattr(exc, "status_code", None)
    if isinstance(status, int):
        return status in _RETRYABLE_STATUS
    name = type(exc).__name__
    return any(k in name for k in ("Timeout", "Connection", "Overloaded"))


async def _call_with_retries(fn, *, max_attempts: int = 3, base_delay: float = 0.5):
    """Run a blocking SDK call off the event loop, retrying transient API errors
    (HTTP 429/5xx, connection/timeout) with exponential backoff + jitter.
    Non-transient errors propagate immediately."""
    attempt = 0
    while True:
        try:
            return await asyncio.to_thread(fn)
        except Exception as exc:
            attempt += 1
            if attempt >= max_attempts or not _is_transient(exc):
                raise
            delay = base_delay * (2 ** (attempt - 1))
            await asyncio.sleep(delay + random.uniform(0, delay * 0.25))


@dataclass
class ToolCall:
    id: str
    name: str
    input: dict
    parse_error: str | None = None


@dataclass
class LLMResponse:
    # When the model is done, `text` is set and `tool_calls` is empty.
    text: str | None
    tool_calls: list[ToolCall]
    # Raw assistant content blocks, appended verbatim to the message history.
    assistant_content: list
    # {"input_tokens": int, "output_tokens": int} for this single turn.
    usage: dict = field(default_factory=dict)


class LLM(Protocol):
    async def respond(
        self,
        system: str,
        messages: list,
        tool_schemas: list,
        on_text_delta: Callable[[str], None] | None = None,
    ) -> LLMResponse: ...


@dataclass
class AgentResult:
    output: str
    steps: list = field(default_factory=list)
    # Token usage summed across every model turn in the loop.
    usage: dict = field(default_factory=lambda: {"input_tokens": 0, "output_tokens": 0})
    # "end_turn" on normal completion, or "max_iterations" / "loop_detected" /
    # "token_budget_exceeded" when terminated early by a guard.
    stop_reason: str = "end_turn"
    compactions: int = 0


async def run_agent_loop(
    llm: LLM,
    system: str,
    user_message: str,
    tools: list[Tool],
    max_iterations: int = 6,
    on_text_delta: Callable[[str], None] | None = None,
    *,
    context_policy: ContextPolicy | None = None,
    initial_history: list[dict[str, Any]] | None = None,
    tool_policy: ToolPolicy | None = None,
) -> AgentResult:
    """Drive the model: while it requests tools, execute them and feed the
    results back; apply context compaction, tool-output bounding, repeat-call
    loop detection, and optional token budget circuit breaking."""
    policy = context_policy or ContextPolicy()
    guard = LoopGuard(
        max_repeats=policy.max_repeat_tool_calls,
        max_strikes=policy.max_deadlock_strikes,
    )
    tool_map = {t.name: t for t in tools}
    schemas = [
        {"name": t.name, "description": t.description, "input_schema": t.input_schema}
        for t in tools
    ]
    messages: list[dict[str, Any]] = []
    for item in initial_history or []:
        role = item.get("role")
        content = item.get("content")
        if role in ("user", "assistant") and content is not None:
            messages.append({"role": role, "content": str(content)})
    messages.append({"role": "user", "content": user_message})
    steps: list[dict] = []
    usage = {"input_tokens": 0, "output_tokens": 0}
    compactions = 0

    def _accumulate(turn: dict) -> None:
        usage["input_tokens"] += int(turn.get("input_tokens", 0) or 0)
        usage["output_tokens"] += int(turn.get("output_tokens", 0) or 0)

    async def _cleanup() -> None:
        cleanups = [tool.cleanup for tool in tools if tool.cleanup is not None]
        if cleanups:
            await asyncio.gather(*(cleanup() for cleanup in cleanups), return_exceptions=True)

    try:
        for _ in range(max(1, max_iterations)):
            messages, did_compact = compact_messages(
                system,
                messages,
                max_context_tokens=policy.max_context_tokens,
                keep_recent_turns=policy.keep_recent_turns,
            )
            if did_compact:
                compactions += 1

            resp = await llm.respond(system, messages, schemas, on_text_delta=on_text_delta)
            _accumulate(resp.usage)
            if not resp.tool_calls:
                return AgentResult(
                    output=resp.text or "",
                    steps=steps,
                    usage=usage,
                    stop_reason="end_turn",
                    compactions=compactions,
                )

            if (
                policy.max_total_tokens is not None
                and policy.max_total_tokens > 0
                and (usage["input_tokens"] + usage["output_tokens"]) >= policy.max_total_tokens
            ):
                return AgentResult(
                    output=resp.text or "(agent stopped: token budget exceeded)",
                    steps=steps,
                    usage=usage,
                    stop_reason="token_budget_exceeded",
                    compactions=compactions,
                )

            messages.append({"role": "assistant", "content": resp.assistant_content})

            async def _run_one(call: ToolCall) -> str:
                if call.parse_error:
                    return f"error: {call.parse_error}"
                blocked_reason = guard.check(call.name, call.input)
                if blocked_reason is not None:
                    return blocked_reason
                tool = tool_map.get(call.name)
                if tool is None:
                    return f"error: unknown tool '{call.name}'"
                if tool_policy is not None:
                    denied = tool_policy.authorize(tool)
                    if denied is not None:
                        return denied
                try:
                    raw = await tool.run(call.input)
                    return bound_tool_output(str(raw), policy.max_tool_output_chars)
                except Exception as exc:  # surface tool errors back to the model
                    return f"error: {exc}"

            # A turn may request several tools at once; run them concurrently
            # (gather preserves order) instead of awaiting each in sequence.
            outputs = await asyncio.gather(*(_run_one(c) for c in resp.tool_calls))

            results = []
            for call, content in zip(resp.tool_calls, outputs):
                steps.append({"tool": call.name, "input": call.input, "output": content})
                results.append(
                    {"type": "tool_result", "tool_use_id": call.id, "content": content}
                )
            messages.append({"role": "user", "content": results})

            if guard.deadlocked:
                return AgentResult(
                    output="(agent stopped: repeated tool-call loop detected)",
                    steps=steps,
                    usage=usage,
                    stop_reason="loop_detected",
                    compactions=compactions,
                )

        return AgentResult(
            output="(agent reached the maximum number of steps without a final answer)",
            steps=steps,
            usage=usage,
            stop_reason="max_iterations",
            compactions=compactions,
        )
    finally:
        await _cleanup()


class AnthropicLLM:
    """Production `LLM` backed by the Anthropic messages API with tool use."""

    def __init__(self, client: Any, model: str, max_tokens: int) -> None:
        self._client = client
        self._model = model
        self._max_tokens = max_tokens

    async def respond(
        self,
        system: str,
        messages: list,
        tool_schemas: list,
        on_text_delta: Callable[[str], None] | None = None,
    ) -> LLMResponse:
        kwargs: dict[str, Any] = {
            "model": self._model,
            "max_tokens": self._max_tokens,
            "messages": messages,
        }
        # Prompt caching: mark the static prefix (tools + system, sent
        # identically on every loop turn) as a cache breakpoint so turns 2..N
        # reuse it. The breakpoint on `system` also caches the tools that
        # precede it; with no system, anchor it on the last tool instead. Below
        # the model's minimum cacheable size Anthropic ignores the marker, so
        # this is always safe.
        if system:
            kwargs["system"] = [
                {"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}
            ]
        if tool_schemas:
            tools = list(tool_schemas)
            if not system:
                tools[-1] = {**tools[-1], "cache_control": {"type": "ephemeral"}}
            kwargs["tools"] = tools
        # The SDK call is synchronous; run it off the event loop, with retries.
        # When a delta callback is present, stream so tokens surface live; the
        # SDK assembles the identical final message, so parsing below is shared.
        if on_text_delta is None:
            msg = await _call_with_retries(lambda: self._client.messages.create(**kwargs))
        else:

            def _stream() -> Any:
                with self._client.messages.stream(**kwargs) as stream:
                    for text in stream.text_stream:
                        on_text_delta(text)
                    return stream.get_final_message()

            msg = await _call_with_retries(_stream)

        usage = {}
        u = getattr(msg, "usage", None)
        if u is not None:
            usage = {
                "input_tokens": getattr(u, "input_tokens", 0) or 0,
                "output_tokens": getattr(u, "output_tokens", 0) or 0,
            }

        text_parts: list[str] = []
        tool_calls: list[ToolCall] = []
        assistant_content: list[dict] = []
        for block in msg.content:
            if block.type == "text":
                text_parts.append(block.text)
                assistant_content.append({"type": "text", "text": block.text})
            elif block.type == "tool_use":
                tool_calls.append(ToolCall(id=block.id, name=block.name, input=block.input))
                assistant_content.append(
                    {
                        "type": "tool_use",
                        "id": block.id,
                        "name": block.name,
                        "input": block.input,
                    }
                )

        if msg.stop_reason == "tool_use":
            return LLMResponse(
                text=None, tool_calls=tool_calls, assistant_content=assistant_content, usage=usage
            )
        return LLMResponse(
            text="".join(text_parts), tool_calls=[], assistant_content=assistant_content, usage=usage
        )


# ── OpenAI-compatible backend ───────────────────────────────────────────────
#
# Any chat-completions API that speaks the OpenAI tool-calling dialect: OpenAI
# itself, Qwen/DashScope, DeepSeek, Zhipu, Moonshot, MiniMax, or a self-hosted
# vLLM/Ollama gateway. This is what makes the agent usable in a China private
# deployment, where the Anthropic API is not reachable.


def _to_openai_tools(tool_schemas: list) -> list:
    return [
        {
            "type": "function",
            "function": {
                "name": t["name"],
                "description": t.get("description", ""),
                "parameters": t.get("input_schema", {"type": "object", "properties": {}}),
            },
        }
        for t in tool_schemas
    ]


def _to_openai_messages(system: str, messages: list) -> list:
    """Translate the loop's Anthropic-shaped history into OpenAI chat messages.

    Keeping the loop's internal format unchanged means AnthropicLLM and the
    existing tests are untouched; only this adapter does the translation.
    """
    out: list[dict[str, Any]] = []
    if system:
        out.append({"role": "system", "content": system})
    for m in messages:
        role = m.get("role")
        content = m.get("content")
        if role == "user" and isinstance(content, str):
            out.append({"role": "user", "content": content})
        elif role == "user" and isinstance(content, list):
            # Anthropic tool_result blocks → OpenAI 'tool' role messages.
            for block in content:
                if block.get("type") == "tool_result":
                    out.append(
                        {
                            "role": "tool",
                            "tool_call_id": block.get("tool_use_id", ""),
                            "content": block.get("content", ""),
                        }
                    )
        elif role == "assistant" and isinstance(content, list):
            text_parts: list[str] = []
            tool_calls: list[dict] = []
            for block in content:
                if block.get("type") == "text":
                    text_parts.append(block.get("text", ""))
                elif block.get("type") == "tool_use":
                    tool_calls.append(
                        {
                            "id": block.get("id", ""),
                            "type": "function",
                            "function": {
                                "name": block.get("name", ""),
                                "arguments": json.dumps(block.get("input", {})),
                            },
                        }
                    )
            msg: dict[str, Any] = {"role": "assistant", "content": "".join(text_parts) or None}
            if tool_calls:
                msg["tool_calls"] = tool_calls
            out.append(msg)
        elif role == "assistant" and isinstance(content, str):
            out.append({"role": "assistant", "content": content})
    return out


class OpenAICompatLLM:
    """Production `LLM` backed by an OpenAI-compatible chat-completions API."""

    def __init__(self, client: Any, model: str, max_tokens: int) -> None:
        self._client = client
        self._model = model
        self._max_tokens = max_tokens

    async def respond(
        self,
        system: str,
        messages: list,
        tool_schemas: list,
        on_text_delta: Callable[[str], None] | None = None,
    ) -> LLMResponse:
        kwargs: dict[str, Any] = {
            "model": self._model,
            "max_tokens": self._max_tokens,
            "messages": _to_openai_messages(system, messages),
        }
        if tool_schemas:
            kwargs["tools"] = _to_openai_tools(tool_schemas)

        # The SDK call is synchronous; run it off the event loop, with retries.
        # With a delta callback, stream and reassemble the completion — text is
        # concatenated and tool-call fragments are accumulated by index (the id
        # and name arrive first, the JSON arguments in pieces).
        if on_text_delta is None:
            completion = await _call_with_retries(
                lambda: self._client.chat.completions.create(**kwargs)
            )
            usage = {}
            u = getattr(completion, "usage", None)
            if u is not None:
                usage = {
                    "input_tokens": getattr(u, "prompt_tokens", 0) or 0,
                    "output_tokens": getattr(u, "completion_tokens", 0) or 0,
                }
            choice = completion.choices[0].message
            text = choice.content or ""
            raw_calls = [
                (tc.id, tc.function.name, tc.function.arguments)
                for tc in (getattr(choice, "tool_calls", None) or [])
            ]
        else:

            def _stream() -> tuple[str, list, dict]:
                skwargs = {
                    **kwargs,
                    "stream": True,
                    "stream_options": {"include_usage": True},
                }
                parts: list[str] = []
                acc: dict[int, dict] = {}
                usage_inner: dict = {}
                for chunk in self._client.chat.completions.create(**skwargs):
                    cu = getattr(chunk, "usage", None)
                    if cu is not None:
                        usage_inner = {
                            "input_tokens": getattr(cu, "prompt_tokens", 0) or 0,
                            "output_tokens": getattr(cu, "completion_tokens", 0) or 0,
                        }
                    if not chunk.choices:
                        continue
                    delta = chunk.choices[0].delta
                    piece = getattr(delta, "content", None)
                    if piece:
                        parts.append(piece)
                        on_text_delta(piece)
                    for tc in getattr(delta, "tool_calls", None) or []:
                        slot = acc.setdefault(tc.index, {"id": "", "name": "", "args": ""})
                        if tc.id:
                            slot["id"] = tc.id
                        fn = getattr(tc, "function", None)
                        if fn is not None:
                            if getattr(fn, "name", None):
                                slot["name"] = fn.name
                            if getattr(fn, "arguments", None):
                                slot["args"] += fn.arguments
                calls = [acc[i] for i in sorted(acc)]
                return "".join(parts), calls, usage_inner

            text, accumulated, usage = await _call_with_retries(_stream)
            raw_calls = [(c["id"], c["name"], c["args"]) for c in accumulated]

        tool_calls: list[ToolCall] = []
        assistant_content: list[dict] = []
        if text:
            assistant_content.append({"type": "text", "text": text})
        for call_id, call_name, args in raw_calls:
            parse_error: str | None = None
            if isinstance(args, str) and args:
                try:
                    decoded = json.loads(args)
                except json.JSONDecodeError as exc:
                    decoded = {}
                    parse_error = f"invalid JSON arguments for tool '{call_name}': {exc}"
                if parse_error is None and not isinstance(decoded, dict):
                    parse_error = (
                        f"tool '{call_name}' arguments must be a JSON object, "
                        f"got {type(decoded).__name__}"
                    )
                    decoded = {}
                parsed = decoded
            elif isinstance(args, dict):
                parsed = args
            elif not args:
                parsed = {}
            else:
                parsed = {}
                parse_error = (
                    f"tool '{call_name}' arguments must be a JSON object, "
                    f"got {type(args).__name__}"
                )
            tool_calls.append(
                ToolCall(id=call_id, name=call_name, input=parsed, parse_error=parse_error)
            )
            assistant_content.append(
                {"type": "tool_use", "id": call_id, "name": call_name, "input": parsed}
            )

        if tool_calls:
            return LLMResponse(
                text=None, tool_calls=tool_calls, assistant_content=assistant_content, usage=usage
            )
        return LLMResponse(
            text=text,
            tool_calls=[],
            assistant_content=assistant_content or [{"type": "text", "text": text}],
            usage=usage,
        )
