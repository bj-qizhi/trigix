# Copyright © 2026 北京祺智科技有限公司. All rights reserved.
# https://www.qzso.com/ · managecode@gmail.com

"""Context engineering primitives for the Agent Loop:

- Fast, offline, CJK-aware token estimation.
- Per-tool-result size bounding (head + tail preservation).
- Two-stage context compaction (fold older tool outputs first, then summarize
  oldest intermediate assistant/tool turns) while preserving valid Anthropic and
  OpenAI tool_use / tool_result pairing.
- LoopGuard to detect repeated identical tool calls and break deadlocks before
  exhausting step or token budgets.
"""

from __future__ import annotations

import json
from dataclasses import dataclass, field
from typing import Any


@dataclass
class ContextPolicy:
    """Budget and safety limits applied during a single `run_agent_loop` call."""

    max_context_tokens: int = 24_000
    max_tool_output_chars: int = 12_000
    keep_recent_turns: int = 2
    max_total_tokens: int | None = None
    max_repeat_tool_calls: int = 3
    max_deadlock_strikes: int = 2


def estimate_tokens(text: str) -> int:
    """Estimate token count without external tokenizer downloads.

    ASCII/Latin runs average ~4 characters per token; CJK and other non-ASCII
    scripts average ~1.5 characters per token.
    """
    if not text:
        return 0
    ascii_chars = sum(1 for ch in text if ord(ch) < 128)
    non_ascii = len(text) - ascii_chars
    est = (ascii_chars + 3) // 4 + int((non_ascii * 2 + 2) // 3)
    return max(1, est)


def _content_to_text(content: Any) -> str:
    if isinstance(content, str):
        return content
    try:
        return json.dumps(content, ensure_ascii=False)
    except (TypeError, ValueError):
        return str(content)


def estimate_messages_tokens(system: str, messages: list[dict[str, Any]]) -> int:
    total = estimate_tokens(system) + 8
    for msg in messages:
        total += 6 + estimate_tokens(_content_to_text(msg.get("content", "")))
    return total


def bound_tool_output(content: str, max_chars: int) -> str:
    """Clamp an oversized tool output while preserving both head and tail."""
    if max_chars <= 0 or len(content) <= max_chars:
        return content
    head_len = max(1, (max_chars * 2) // 3)
    tail_len = max(1, max_chars - head_len)
    omitted = len(content) - head_len - tail_len
    return (
        f"{content[:head_len]}\n"
        f"[... truncated {omitted} chars of tool output ...]\n"
        f"{content[-tail_len:]}"
    )


def _fold_tool_result_content(raw: str, preview_chars: int = 280) -> str:
    if len(raw) <= preview_chars + 48:
        return raw
    preview = raw[:preview_chars].replace("\n", " ").strip()
    return f"[compacted tool_result ({len(raw)} chars): {preview}...]"


def _summarize_dropped_pair(assistant_msg: dict[str, Any], user_msg: dict[str, Any]) -> str:
    tools: list[str] = []
    for blk in assistant_msg.get("content") or []:
        if isinstance(blk, dict) and blk.get("type") == "tool_use":
            tools.append(str(blk.get("name", "tool")))
    snippets: list[str] = []
    for blk in user_msg.get("content") or []:
        if isinstance(blk, dict) and blk.get("type") == "tool_result":
            txt = str(blk.get("content", "")).replace("\n", " ").strip()
            snippets.append(txt[:120] + ("..." if len(txt) > 120 else ""))
    if tools:
        return f"- called {', '.join(tools)} -> {'; '.join(snippets) or 'ok'}"
    text = _content_to_text(assistant_msg.get("content", "")).replace("\n", " ").strip()
    return f"- assistant turn: {text[:160]}"


def compact_messages(
    system: str,
    messages: list[dict[str, Any]],
    *,
    max_context_tokens: int,
    keep_recent_turns: int = 2,
) -> tuple[list[dict[str, Any]], bool]:
    """Compact `messages` in-place copy when estimated tokens exceed budget.

    Returns `(messages, compacted)` while always preserving:
    1. The initial user message (task prompt).
    2. Valid alternating `assistant(tool_use)` -> `user(tool_result)` pairing.
    3. The most recent `keep_recent_turns` turn pairs verbatim.
    """
    if max_context_tokens <= 0 or estimate_messages_tokens(system, messages) <= max_context_tokens:
        return messages, False

    working = json.loads(json.dumps(messages))
    compacted = False

    # Preserve the first user prompt (index 0) and the trailing recent turn pairs.
    protected_tail = max(2, keep_recent_turns * 2)
    fold_end = max(1, len(working) - protected_tail)

    # Stage 1: fold verbose tool_result payloads in older turns.
    for idx in range(1, fold_end):
        msg = working[idx]
        if msg.get("role") == "user" and isinstance(msg.get("content"), list):
            for blk in msg["content"]:
                if isinstance(blk, dict) and blk.get("type") == "tool_result":
                    old_val = str(blk.get("content", ""))
                    new_val = _fold_tool_result_content(old_val)
                    if new_val != old_val:
                        blk["content"] = new_val
                        compacted = True

    if estimate_messages_tokens(system, working) <= max_context_tokens:
        return working, compacted

    # Stage 2: collapse oldest intermediate (assistant, user) turn pairs into a
    # concise summary prepended onto the original user task message.
    summaries: list[str] = []
    while (
        len(working) > 1 + protected_tail
        and estimate_messages_tokens(system, working) > max_context_tokens
    ):
        # Drop an atomic (assistant, user) pair right after index 0 when paired.
        if (
            len(working) >= 3
            and working[1].get("role") == "assistant"
            and working[2].get("role") == "user"
        ):
            summaries.append(_summarize_dropped_pair(working[1], working[2]))
            del working[1:3]
            compacted = True
        else:
            dropped = working.pop(1)
            snippet = _content_to_text(dropped.get("content", ""))[:160]
            summaries.append(f"- {dropped.get('role', 'msg')}: {snippet}")
            compacted = True

    if summaries:
        summary_block = (
            "\n\n[Compacted earlier steps]\n" + "\n".join(summaries)
        )
        first = working[0]
        if isinstance(first.get("content"), str):
            first["content"] = first["content"] + summary_block
        else:
            first["content"] = _content_to_text(first.get("content", "")) + summary_block

    return working, compacted


@dataclass
class LoopGuard:
    """Detects repeated identical tool invocations to prevent agent deadlocks."""

    max_repeats: int = 3
    max_strikes: int = 2
    _counts: dict[str, int] = field(default_factory=dict)
    _strikes: int = 0

    @staticmethod
    def signature(name: str, args: dict[str, Any]) -> str:
        try:
            canonical = json.dumps(args, sort_keys=True, ensure_ascii=False)
        except (TypeError, ValueError):
            canonical = str(args)
        return f"{name}:{canonical}"

    def check(self, name: str, args: dict[str, Any]) -> str | None:
        """Record a tool call. Returns an error message if blocked by repeat cap."""
        if self.max_repeats <= 0:
            return None
        sig = self.signature(name, args)
        count = self._counts.get(sig, 0) + 1
        self._counts[sig] = count
        if count > self.max_repeats:
            self._strikes += 1
            return (
                f"error: repeated identical call to tool '{name}' blocked "
                f"(attempt {count} > limit {self.max_repeats}); "
                "adjust arguments or provide a final answer."
            )
        return None

    @property
    def deadlocked(self) -> bool:
        return self.max_strikes > 0 and self._strikes >= self.max_strikes
