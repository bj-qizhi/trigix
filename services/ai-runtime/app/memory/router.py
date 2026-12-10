# Copyright © 2026 北京祺智科技有限公司. All rights reserved.
# https://www.qzso.com/ · managecode@gmail.com

"""FastAPI router for tenant-isolated Session Memory and Long-Term Memory."""

from __future__ import annotations

import os
from typing import Any

from fastapi import APIRouter, HTTPException, Query
from pydantic import BaseModel, Field

from .store import InMemoryMemoryStore, MemoryStore, PostgresMemoryStore

router = APIRouter(prefix="/v1/memory", tags=["memory"])

_store: MemoryStore | None = None


async def get_memory_store() -> MemoryStore:
    """Return the active memory store (PostgreSQL + pgvector when DATABASE_URL
    is configured, else process-local InMemoryMemoryStore)."""
    global _store
    if _store is not None:
        return _store
    dsn = os.environ.get("DATABASE_URL", "").strip()
    if dsn:
        try:
            _store = await PostgresMemoryStore.connect(dsn)
            return _store
        except Exception:
            pass
    _store = InMemoryMemoryStore()
    return _store


def set_memory_store(store: MemoryStore | None) -> None:
    """Test seam for injecting an isolated store."""
    global _store
    _store = store


class SessionMessageIn(BaseModel):
    role: str
    content: str


class AppendSessionRequest(BaseModel):
    tenant_id: str
    messages: list[SessionMessageIn] = Field(default_factory=list)
    max_messages: int = 20


class SessionMessageOut(BaseModel):
    role: str
    content: str
    seq: int
    created_at: int


class SessionResponse(BaseModel):
    session_id: str
    summary: str
    messages: list[SessionMessageOut]


class PutLongTermRequest(BaseModel):
    tenant_id: str
    namespace: str = "default"
    key: str = ""
    content: str
    metadata: dict[str, Any] = Field(default_factory=dict)
    importance: float = 0.5


class SearchLongTermRequest(BaseModel):
    tenant_id: str
    namespace: str = "default"
    query: str
    top_k: int = 5
    min_score: float | None = None


class LongTermMemoryOut(BaseModel):
    id: str
    tenant_id: str
    namespace: str
    key: str
    content: str
    metadata: dict[str, Any]
    importance: float
    score: float
    created_at: int
    updated_at: int


@router.get("/sessions/{session_id}", response_model=SessionResponse)
async def get_session_memory(
    session_id: str,
    tenant_id: str = Query(..., min_length=1),
    limit: int = Query(default=20, ge=1, le=200),
) -> SessionResponse:
    store = await get_memory_store()
    try:
        state = await store.get_session(tenant_id, session_id, limit=limit)
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc
    return SessionResponse(
        session_id=state.session_id,
        summary=state.summary,
        messages=[
            SessionMessageOut(
                role=m.role, content=m.content, seq=m.seq, created_at=m.created_at
            )
            for m in state.messages
        ],
    )


@router.post("/sessions/{session_id}/messages", response_model=SessionResponse)
async def append_session_memory(
    session_id: str, req: AppendSessionRequest
) -> SessionResponse:
    store = await get_memory_store()
    try:
        state = await store.append_session_messages(
            req.tenant_id,
            session_id,
            [(m.role, m.content) for m in req.messages],
            max_messages=req.max_messages,
        )
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc
    return SessionResponse(
        session_id=state.session_id,
        summary=state.summary,
        messages=[
            SessionMessageOut(
                role=m.role, content=m.content, seq=m.seq, created_at=m.created_at
            )
            for m in state.messages
        ],
    )


@router.delete("/sessions/{session_id}")
async def clear_session_memory(
    session_id: str, tenant_id: str = Query(..., min_length=1)
) -> dict[str, Any]:
    store = await get_memory_store()
    try:
        deleted = await store.clear_session(tenant_id, session_id)
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc
    return {"ok": True, "deleted": deleted}


@router.post("/long-term", response_model=LongTermMemoryOut)
async def put_long_term_memory(req: PutLongTermRequest) -> LongTermMemoryOut:
    store = await get_memory_store()
    try:
        entry = await store.put_long_term(
            req.tenant_id,
            req.content,
            namespace=req.namespace,
            key=req.key,
            metadata=req.metadata,
            importance=req.importance,
        )
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc
    return LongTermMemoryOut(
        id=entry.id,
        tenant_id=entry.tenant_id,
        namespace=entry.namespace,
        key=entry.key,
        content=entry.content,
        metadata=entry.metadata,
        importance=entry.importance,
        score=entry.score,
        created_at=entry.created_at,
        updated_at=entry.updated_at,
    )


@router.post("/long-term/search", response_model=list[LongTermMemoryOut])
async def search_long_term_memory(
    req: SearchLongTermRequest,
) -> list[LongTermMemoryOut]:
    store = await get_memory_store()
    try:
        hits = await store.search_long_term(
            req.tenant_id,
            req.query,
            namespace=req.namespace,
            top_k=req.top_k,
            min_score=req.min_score,
        )
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc
    return [
        LongTermMemoryOut(
            id=h.id,
            tenant_id=h.tenant_id,
            namespace=h.namespace,
            key=h.key,
            content=h.content,
            metadata=h.metadata,
            importance=h.importance,
            score=h.score,
            created_at=h.created_at,
            updated_at=h.updated_at,
        )
        for h in hits
    ]


@router.delete("/long-term/{memory_id}")
async def delete_long_term_memory(
    memory_id: str, tenant_id: str = Query(..., min_length=1)
) -> dict[str, Any]:
    store = await get_memory_store()
    try:
        deleted = await store.delete_long_term(tenant_id, memory_id)
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc
    if not deleted:
        raise HTTPException(status_code=404, detail="MemoryNotFound")
    return {"ok": True, "deleted": True}
