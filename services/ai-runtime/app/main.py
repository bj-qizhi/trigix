# Copyright © 2026 北京祺智科技有限公司. All rights reserved.
# https://www.qzso.com/ · managecode@gmail.com

import asyncio
from contextlib import asynccontextmanager
import json
import os
import re
from typing import Any

import anthropic
from fastapi import FastAPI, Header, HTTPException, Response
from fastapi.responses import StreamingResponse
from pydantic import BaseModel

from .agent.context import ContextPolicy
from .agent.loop import run_agent_loop
from .agent.tools import ToolPolicy, build_tools
from .auth import AiRuntimeAuthMiddleware, validate_auth_config
from .mcp.client import discover_mcp_tools
from .memory.router import get_memory_store, router as memory_router
from .model_gateway import build_llm
from .rag.router import router as rag_router
from .skills.registry import format_skill_catalog, skill_load_tool
from .skills.router import get_skill_registry, router as skills_router


@asynccontextmanager
async def _lifespan(_app: FastAPI):
    validate_auth_config()
    yield


app = FastAPI(title="Trigix AI Runtime", lifespan=_lifespan)
app.add_middleware(AiRuntimeAuthMiddleware)
app.include_router(rag_router)
app.include_router(memory_router)
app.include_router(skills_router)

# Active execution tasks keyed by (tenant_id, execution_id) so an explicit
# DELETE /v1/executions/{execution_id} cancels in-flight buffered or streaming
# agent loops and triggers tool cleanup (e.g. closing browser sessions).
_active_execution_tasks: dict[tuple[str, str], set[asyncio.Task[Any]]] = {}


def _register_execution_task(
    tenant_id: str, execution_id: str, task: asyncio.Task[Any]
) -> tuple[str, str] | None:
    if not execution_id:
        return None
    key = (tenant_id, execution_id)
    _active_execution_tasks.setdefault(key, set()).add(task)
    return key


def _unregister_execution_task(key: tuple[str, str] | None, task: asyncio.Task[Any]) -> None:
    if key is None:
        return
    tasks = _active_execution_tasks.get(key)
    if tasks is not None:
        tasks.discard(task)
        if not tasks:
            _active_execution_tasks.pop(key, None)


@app.delete("/v1/executions/{execution_id}", status_code=204)
async def cancel_execution(
    execution_id: str,
    x_trigix_tenant_id: str | None = Header(default=None, alias="x-trigix-tenant-id"),
) -> Response:
    tenant_id = (x_trigix_tenant_id or "").strip()
    if not tenant_id:
        raise HTTPException(status_code=401, detail="MissingTenant")
    key = (tenant_id, execution_id)
    tasks = list(_active_execution_tasks.get(key, ()))
    if not tasks:
        raise HTTPException(status_code=404, detail="ExecutionNotFound")
    for task in tasks:
        task.cancel()
    return Response(status_code=204)

class AgentNodeRequest(BaseModel):
    tenant_id: str = ""
    execution_id: str = ""
    node_id: str
    node_config: dict[str, Any]
    input_json: str
    node_outputs: dict[str, str] = {}


class AgentNodeResponse(BaseModel):
    output_json: str


@app.get("/healthz")
def healthz() -> dict[str, str]:
    return {"status": "ok"}


def _build_llm(config: dict[str, Any], model: str, max_tokens: int):
    # Compatibility seam for tests and callers that patch the old local helper.
    return build_llm(config, model, max_tokens)


def _build_context_policy(config: dict[str, Any]) -> ContextPolicy:
    env_max_total = os.environ.get("AGENT_MAX_TOTAL_TOKENS", "").strip()
    raw_total = config.get("max_total_tokens")
    if raw_total is None and env_max_total.isdigit():
        raw_total = int(env_max_total)
    max_total = int(raw_total) if raw_total is not None and int(raw_total) > 0 else None
    return ContextPolicy(
        max_context_tokens=int(config.get("max_context_tokens", 24_000)),
        max_tool_output_chars=int(config.get("max_tool_output_chars", 12_000)),
        keep_recent_turns=int(config.get("keep_recent_turns", 2)),
        max_total_tokens=max_total,
        max_repeat_tool_calls=int(config.get("max_repeat_tool_calls", 3)),
    )


def _build_tool_policy(config: dict[str, Any]) -> ToolPolicy | None:
    allowed_perms = config.get("allowed_permissions")
    denied_tools = config.get("denied_tools")
    auto_approve = bool(config.get("auto_approve_tools", False))
    if allowed_perms is None and not denied_tools and not auto_approve:
        # Still construct default ToolPolicy so tools with requires_approval=True
        # fail closed unless auto_approve_tools=True is explicitly configured.
        return ToolPolicy(allowed_permissions=None, denied_tools=set(), auto_approve=False)
    return ToolPolicy(
        allowed_permissions=(
            {str(p) for p in allowed_perms} if isinstance(allowed_perms, list) else None
        ),
        denied_tools=(
            {str(t) for t in denied_tools} if isinstance(denied_tools, list) else set()
        ),
        auto_approve=auto_approve,
    )


async def _prepare_agent(request: AgentNodeRequest):
    """Resolve everything a run needs (llm, prompts, tools, memory, policy)
    from the request. Shared by the buffered and streaming agent endpoints."""
    config = request.node_config
    model = config.get("model", "claude-sonnet-4-6")
    system_prompt = config.get("system_prompt", "You are a helpful AI assistant.")
    # Resolve {{input.…}} / {{node_id.…}} in the system prompt too (the user
    # message is already templated in _build_user_message).
    system_prompt = _resolve_template(
        system_prompt, request.input_json, request.node_outputs
    )
    max_tokens = int(config.get("max_tokens", 1024))

    user_message = _build_user_message(config, request.input_json, request.node_outputs)

    # Resolve the agent's tool set. `calculator` is always available; `rag_search`
    # is added when configured and a knowledge-base store is reachable.
    tool_names = config.get("tools") or []
    if "browser" in tool_names:
        system_prompt += (
            "\n\nBrowser safety policy: operate only on the configured allowed hosts and actions. "
            "Never attempt CAPTCHA solving, anti-bot evasion, fingerprint spoofing, or access-control bypass. "
            "Close the Browser Session when the task is complete."
        )
    store = None
    if "rag_search" in tool_names:
        try:
            from .rag.router import get_store

            store = await get_store()
        except Exception:
            store = None  # no DB → rag_search silently unavailable

    # Prefer authenticated host tenant_id; fall back to config only when unset.
    effective_tenant = (request.tenant_id or "").strip() or str(
        config.get("tenant_id", "tenant-1")
    ).strip()
    session_id = _resolve_template(
        str(config.get("session_id") or ""), request.input_json, request.node_outputs
    ).strip()
    memory_namespace = (
        _resolve_template(
            str(config.get("memory_namespace") or "default"),
            request.input_json,
            request.node_outputs,
        ).strip()
        or "default"
    )
    memory_enabled = (
        "memory" in tool_names
        or bool(session_id)
        or bool(config.get("memory_recall"))
    )
    memory_store = await get_memory_store() if memory_enabled else None

    initial_history: list[dict[str, Any]] = []
    if memory_store is not None and effective_tenant:
        if session_id:
            session_limit = max(1, min(int(config.get("session_max_messages", 20)), 100))
            session_state = await memory_store.get_session(
                effective_tenant, session_id, limit=session_limit
            )
            if session_state.summary:
                system_prompt += (
                    "\n\n<session_summary>\n"
                    f"{session_state.summary}\n"
                    "</session_summary>"
                )
            initial_history = [
                {"role": m.role, "content": m.content} for m in session_state.messages
            ]

        auto_recall = bool(config.get("memory_recall")) or (
            "memory" in tool_names and bool(config.get("memory_auto_recall", True))
        )
        if auto_recall and user_message.strip():
            recall_k = max(1, min(int(config.get("memory_top_k", 5)), 20))
            recalled = await memory_store.search_long_term(
                effective_tenant,
                user_message,
                namespace=memory_namespace,
                top_k=recall_k,
            )
            if recalled:
                lines = "\n".join(f"- [{h.key}] {h.content}" for h in recalled)
                system_prompt += f"\n\n<recalled_memory>\n{lines}\n</recalled_memory>"

    node_tools = config.get("node_tools") if isinstance(config.get("node_tools"), list) else []
    http_allow_hosts = config.get("http_allow_hosts")
    if not isinstance(http_allow_hosts, list):
        env_allow = os.environ.get("AGENT_HTTP_ALLOW_HOSTS", "").strip()
        http_allow_hosts = [h.strip() for h in env_allow.split(",") if h.strip()] or None
    http_allow_public = bool(config.get("http_allow_public")) or os.environ.get(
        "AGENT_HTTP_ALLOW_PUBLIC", ""
    ).strip().lower() in ("1", "true", "yes")
    tools = build_tools(
        tool_names,
        store=store,
        tenant_id=effective_tenant,
        default_kb=str(config.get("kb", "")),
        node_tools=node_tools,
        http_allow_hosts=http_allow_hosts,
        http_allow_public=http_allow_public,
        browser_runtime_base_url=os.environ.get("BROWSER_RUNTIME_BASE_URL", "").strip(),
        browser_runtime_auth_token=os.environ.get("BROWSER_RUNTIME_AUTH_TOKEN", "").strip(),
        browser_tenant_id=request.tenant_id,
        browser_execution_id=request.execution_id,
        browser_allowed_hosts=config.get("browser_allowed_hosts"),
        browser_allowed_actions=config.get("browser_allowed_actions"),
        browser_max_steps=int(config.get("browser_max_steps", 12)),
        browser_max_duration_seconds=int(config.get("browser_max_duration_seconds", 120)),
        memory_store=memory_store,
        memory_namespace=memory_namespace,
    )

    # MCP Client discovery: adapt remote MCP tools under the same SSRF/egress rules.
    mcp_servers = config.get("mcp_servers")
    if isinstance(mcp_servers, list) and mcp_servers:
        mcp_allow_hosts = config.get("mcp_allow_hosts")
        if not isinstance(mcp_allow_hosts, list):
            env_mcp_allow = os.environ.get("AGENT_MCP_ALLOW_HOSTS", "").strip()
            mcp_allow_hosts = (
                [h.strip() for h in env_mcp_allow.split(",") if h.strip()]
                or http_allow_hosts
            )
        mcp_tools = await discover_mcp_tools(
            mcp_servers,
            allow_hosts=mcp_allow_hosts,
            allow_public=http_allow_public,
        )
        tools.extend(mcp_tools)

    # Runtime Skill / Capability progressive disclosure:
    # Level 1 injects a compact <available_skills> index; Level 2 exposes
    # `skill_load(name, version?)` for on-demand full instruction loading.
    active_skills_cfg = config.get("active_skills") if isinstance(config.get("active_skills"), list) else []
    skills_enabled = bool(config.get("enable_skills")) or "skills" in tool_names or bool(active_skills_cfg)
    if skills_enabled and effective_tenant:
        skill_reg = await get_skill_registry()
        tenant_skills = await skill_reg.list_skills(effective_tenant)
        catalog = format_skill_catalog(tenant_skills)
        if catalog:
            system_prompt += f"\n\n{catalog}"
        tools.append(skill_load_tool(skill_reg, effective_tenant))

        # Pre-load any explicitly pinned skills (`name` or `name@version`).
        for ref in active_skills_cfg:
            raw_ref = str(ref or "").strip()
            if not raw_ref:
                continue
            skill_name, _, pinned_ver = raw_ref.partition("@")
            loaded = await skill_reg.get_skill(
                effective_tenant, skill_name.strip(), version=pinned_ver.strip() or None
            )
            if loaded is not None:
                system_prompt += (
                    f"\n\n<active_skill name=\"{loaded.name}\" version=\"{loaded.version}\">\n"
                    f"{loaded.instructions}\n"
                    "</active_skill>"
                )

    max_iterations = int(config.get("max_iterations", 6))
    llm = _build_llm(config, model, max_tokens)
    policy = _build_context_policy(config)
    tool_policy = _build_tool_policy(config)
    session_meta = (
        (memory_store, effective_tenant, session_id, int(config.get("session_max_messages", 20)))
        if (memory_store is not None and effective_tenant and session_id)
        else None
    )
    return (
        llm,
        system_prompt,
        user_message,
        tools,
        max_iterations,
        policy,
        initial_history,
        session_meta,
        tool_policy,
    )


def _assemble_output(result) -> str:
    """Fold an AgentResult into the node's output_json — the model's own fields
    plus the usage and tool-call trace, without clobbering either."""
    try:
        parsed = json.loads(result.output)
    except (json.JSONDecodeError, ValueError):
        parsed = {"text": result.output}
    # `_agent_steps` is [{tool, input, output}] per step so the run is
    # observable/debuggable downstream instead of being discarded.
    if isinstance(parsed, dict):
        parsed.setdefault("_agent_usage", result.usage)
        parsed.setdefault("_agent_steps", result.steps)
        stop_reason = getattr(result, "stop_reason", "end_turn")
        parsed.setdefault("_agent_stop_reason", stop_reason)
        if stop_reason != "end_turn":
            parsed.setdefault("_agent_truncated", True)
        compactions = int(getattr(result, "compactions", 0) or 0)
        if compactions > 0:
            parsed.setdefault("_agent_compactions", compactions)
    return json.dumps(parsed)


async def _persist_session_turn(session_meta, user_message: str, assistant_output: str) -> None:
    if session_meta is None:
        return
    memory_store, tenant_id, session_id, max_messages = session_meta
    await memory_store.append_session_messages(
        tenant_id,
        session_id,
        [("user", user_message), ("assistant", assistant_output)],
        max_messages=max_messages,
    )


def _unpack_prepared(prepared: tuple):
    # Backwards-compatible with tests that monkeypatch `_prepare_agent` to
    # return the historical 5-tuple `(llm, system, user, tools, max_iterations)`.
    if len(prepared) == 5:
        llm, system_prompt, user_message, tools, max_iterations = prepared
        return llm, system_prompt, user_message, tools, max_iterations, None, None, None, None
    if len(prepared) == 8:
        return (*prepared, None)
    return prepared


@app.post("/v1/nodes/agent", response_model=AgentNodeResponse)
async def run_agent_node(request: AgentNodeRequest) -> AgentNodeResponse:
    (
        llm,
        system_prompt,
        user_message,
        tools,
        max_iterations,
        policy,
        initial_history,
        session_meta,
        tool_policy,
    ) = _unpack_prepared(await _prepare_agent(request))
    task = asyncio.create_task(
        run_agent_loop(
            llm,
            system_prompt,
            user_message,
            tools,
            max_iterations,
            context_policy=policy,
            initial_history=initial_history,
            tool_policy=tool_policy,
        )
    )
    reg_key = _register_execution_task(request.tenant_id, request.execution_id, task)
    try:
        result = await task
    except asyncio.CancelledError as exc:
        raise HTTPException(status_code=409, detail="ExecutionCancelled") from exc
    except anthropic.APIError as exc:
        raise HTTPException(status_code=502, detail=f"Anthropic API error: {exc}") from exc
    finally:
        _unregister_execution_task(reg_key, task)

    await _persist_session_turn(session_meta, user_message, result.output)
    return AgentNodeResponse(output_json=_assemble_output(result))


@app.post("/v1/nodes/agent/stream")
async def run_agent_node_stream(request: AgentNodeRequest) -> StreamingResponse:
    """Same agent run, streamed: emits `data: {"delta": "..."}` SSE frames as the
    model generates text, then a final `data: {"done": true, "output_json": ...}`
    (or `{"error": ...}`). The buffered endpoint above is unchanged; callers that
    don't want live tokens keep using it."""
    (
        llm,
        system_prompt,
        user_message,
        tools,
        max_iterations,
        policy,
        initial_history,
        session_meta,
        tool_policy,
    ) = _unpack_prepared(await _prepare_agent(request))
    loop = asyncio.get_running_loop()
    queue: asyncio.Queue = asyncio.Queue()

    def on_delta(text: str) -> None:
        # Called from the SDK worker thread → hop back onto the event loop.
        loop.call_soon_threadsafe(queue.put_nowait, {"delta": text})

    async def drive() -> None:
        try:
            result = await run_agent_loop(
                llm,
                system_prompt,
                user_message,
                tools,
                max_iterations,
                on_text_delta=on_delta,
                context_policy=policy,
                initial_history=initial_history,
                tool_policy=tool_policy,
            )
            await _persist_session_turn(session_meta, user_message, result.output)
            payload = {"done": True, "output_json": _assemble_output(result)}
        except asyncio.CancelledError:
            payload = {"cancelled": True, "error": "ExecutionCancelled"}
        except Exception as exc:  # surface the failure to the client, then stop
            payload = {"error": str(exc)}
        loop.call_soon_threadsafe(queue.put_nowait, payload)

    task = asyncio.create_task(drive())
    reg_key = _register_execution_task(request.tenant_id, request.execution_id, task)

    async def gen():
        try:
            yield f"data: {json.dumps({'started': True})}\n\n"
            while True:
                item = await queue.get()
                yield f"data: {json.dumps(item)}\n\n"
                if "done" in item or "error" in item:
                    break
        finally:
            if not task.done():
                task.cancel()
            await asyncio.gather(task, return_exceptions=True)
            _unregister_execution_task(reg_key, task)

    return StreamingResponse(gen(), media_type="text/event-stream")


# ── RAG end-to-end generation ────────────────────────────────────────────────
# Retrieve from a knowledge base, stuff the chunks into a grounded prompt, and
# have an LLM answer — so a `rag` node in "generate" mode returns a finished
# answer (+ its sources) instead of only raw chunks.


class RagGenerateRequest(BaseModel):
    tenant_id: str
    kb: str
    query: str
    top_k: int = 4
    mode: str = "vector"
    min_score: float | None = None
    rerank: bool = False
    model: str = "claude-sonnet-4-6"
    system_prompt: str = (
        "You are a helpful assistant. Answer the question using ONLY the provided "
        "context. If the context does not contain the answer, say you don't know "
        "rather than guessing."
    )
    max_tokens: int = 1024
    api_key: str | None = None
    base_url: str | None = None
    provider: str | None = None


class RagSource(BaseModel):
    doc_id: str
    chunk_index: int
    content: str
    score: float


class RagGenerateResponse(BaseModel):
    answer: str
    sources: list[RagSource]
    usage: dict


async def _rag_retrieve(req: RagGenerateRequest):
    from .rag.router import get_store

    store = await get_store()
    top_k = max(1, min(req.top_k, 50))
    mode = req.mode if req.mode in ("vector", "hybrid") else "vector"
    return await store.query(
        req.tenant_id, req.kb, req.query, top_k,
        mode=mode, min_score=req.min_score, rerank=req.rerank,
    )


def _rag_llm(req: RagGenerateRequest):
    config = {
        "model": req.model,
        "api_key": req.api_key,
        "base_url": req.base_url,
        "provider": req.provider,
    }
    return _build_llm(config, req.model, req.max_tokens)


def _rag_prompt(query: str, hits) -> str:
    context = (
        "\n\n".join(f"[{i + 1}] {h.content}" for i, h in enumerate(hits))
        if hits
        else "(no relevant context found)"
    )
    return f"Context:\n{context}\n\nQuestion: {query}"


def _rag_sources(hits) -> list[RagSource]:
    return [
        RagSource(doc_id=h.doc_id, chunk_index=h.chunk_index, content=h.content, score=h.score)
        for h in hits
    ]


@app.post("/v1/rag/generate", response_model=RagGenerateResponse)
async def rag_generate(req: RagGenerateRequest) -> RagGenerateResponse:
    hits = await _rag_retrieve(req)
    llm = _rag_llm(req)
    try:
        resp = await llm.respond(
            req.system_prompt,
            [{"role": "user", "content": _rag_prompt(req.query, hits)}],
            [],
        )
    except anthropic.APIError as exc:
        raise HTTPException(status_code=502, detail=f"LLM error: {exc}") from exc
    return RagGenerateResponse(answer=resp.text or "", sources=_rag_sources(hits), usage=resp.usage)


@app.post("/v1/rag/generate/stream")
async def rag_generate_stream(req: RagGenerateRequest) -> StreamingResponse:
    """Streaming RAG generate: `data:{"delta":…}` frames, then a final
    `{"done": true, "output_json": …}` / `{"error": …}` — the same frame shape as
    the agent stream, so the executor consumes both identically."""
    hits = await _rag_retrieve(req)
    llm = _rag_llm(req)
    loop = asyncio.get_running_loop()
    queue: asyncio.Queue = asyncio.Queue()

    def on_delta(text: str) -> None:
        loop.call_soon_threadsafe(queue.put_nowait, {"delta": text})

    async def drive() -> None:
        try:
            resp = await llm.respond(
                req.system_prompt,
                [{"role": "user", "content": _rag_prompt(req.query, hits)}],
                [],
                on_text_delta=on_delta,
            )
            output = json.dumps({
                "answer": resp.text or "",
                "sources": [s.model_dump() for s in _rag_sources(hits)],
                "usage": resp.usage,
            })
            payload = {"done": True, "output_json": output}
        except Exception as exc:
            payload = {"error": str(exc)}
        loop.call_soon_threadsafe(queue.put_nowait, payload)

    task = asyncio.create_task(drive())

    async def gen():
        try:
            yield f"data: {json.dumps({'started': True})}\n\n"
            while True:
                item = await queue.get()
                yield f"data: {json.dumps(item)}\n\n"
                if "done" in item or "error" in item:
                    break
        finally:
            if not task.done():
                task.cancel()
            await asyncio.gather(task, return_exceptions=True)

    return StreamingResponse(gen(), media_type="text/event-stream")


def _resolve_template(template: str, input_json: str, node_outputs: dict[str, str]) -> str:
    """Replace {{expr}} patterns. expr = 'input', 'input.a.b', 'node_id', 'node_id.a.b'."""

    def resolve_expr(raw_expr: str) -> str:
        expr = raw_expr.strip()
        parts = expr.split(".", 1)
        root, path = parts[0], parts[1] if len(parts) > 1 else None
        raw = input_json if root == "input" else node_outputs.get(root, "")
        if not raw:
            return ""
        if path is None:
            return raw
        try:
            data: Any = json.loads(raw)
            for key in path.split("."):
                if isinstance(data, dict):
                    data = data.get(key, "")
                elif isinstance(data, list) and key.isdigit():
                    data = data[int(key)]
                else:
                    return ""
            return "" if data is None else str(data)
        except (json.JSONDecodeError, IndexError):
            return ""

    # Parse placeholders in one forward pass. A user-controlled template can
    # contain arbitrarily many opening delimiters, so a backtracking regular
    # expression is inappropriate here. Malformed/empty placeholders remain
    # literal and scanning always resumes after the consumed delimiter.
    rendered: list[str] = []
    cursor = 0
    while cursor < len(template):
        start = template.find("{{", cursor)
        if start < 0:
            rendered.append(template[cursor:])
            break
        rendered.append(template[cursor:start])
        first_close = template.find("}", start + 2)
        if first_close < 0:
            rendered.append(template[start:])
            break
        has_pair = first_close + 1 < len(template) and template[first_close + 1] == "}"
        if has_pair and first_close > start + 2:
            rendered.append(resolve_expr(template[start + 2:first_close]))
            cursor = first_close + 2
        else:
            rendered.append(template[start:first_close + 1])
            cursor = first_close + 1
    return "".join(rendered)


def _build_user_message(
    config: dict[str, Any],
    input_json: str,
    node_outputs: dict[str, str],
) -> str:
    template = config.get("prompt_template")
    if template:
        return _resolve_template(template, input_json, node_outputs)

    parts = [f"Input: {input_json}"]
    if node_outputs:
        parts.append("Prior node outputs:")
        for node_id, output in node_outputs.items():
            parts.append(f"  {node_id}: {output}")
    return "\n".join(parts)
