# Copyright © 2026 北京祺智科技有限公司. All rights reserved.
# https://www.qzso.com/ · managecode@gmail.com

"""Tenant-isolated Session Memory and Long-Term Memory stores.

Both layers enforce strict tenant scoping (fail-closed on empty tenant_id).
In production with PostgreSQL + pgvector, `PostgresMemoryStore` creates
`af_agent_session_memories` and `af_agent_long_term_memories` with Row Level
Security (`tenant_isolation` policy) and sets `app.tenant_id` per transaction.
When `DATABASE_URL` is absent (local dev / unit tests), `InMemoryMemoryStore`
provides identical semantics with in-process cosine + lexical search.
"""

from __future__ import annotations

import asyncio
import json
import math
import re
import time
import uuid
from dataclasses import dataclass, field
from typing import Any, Protocol

import asyncpg

from ..rag.embeddings import EMBED_DIM, backend_name, embed_one

_TOKEN_RE = re.compile(r"[A-Za-z0-9_]+|[\u4e00-\u9fff]")


def _require_tenant(tenant_id: str) -> str:
    cleaned = (tenant_id or "").strip()
    if not cleaned:
        raise ValueError("tenant_id is required")
    return cleaned


def _vec_literal(vec: list[float]) -> str:
    return "[" + ",".join(repr(float(x)) for x in vec) + "]"


def _cosine_similarity(a: list[float], b: list[float]) -> float:
    dot = sum(x * y for x, y in zip(a, b))
    na = math.sqrt(sum(x * x for x in a))
    nb = math.sqrt(sum(y * y for y in b))
    if na == 0.0 or nb == 0.0:
        return 0.0
    return dot / (na * nb)


def _lexical_overlap(query: str, content: str) -> float:
    q_tokens = set(_TOKEN_RE.findall(query.lower()))
    if not q_tokens:
        return 0.0
    c_tokens = set(_TOKEN_RE.findall(content.lower()))
    if not c_tokens:
        return 0.0
    return len(q_tokens & c_tokens) / len(q_tokens)


def _fold_session_summary(existing: str, dropped: list[tuple[str, str]]) -> str:
    lines: list[str] = [existing.strip()] if existing.strip() else []
    for role, content in dropped:
        compact = content.replace("\n", " ").strip()
        if len(compact) > 160:
            compact = compact[:160] + "..."
        lines.append(f"- {role}: {compact}")
    joined = "\n".join(lines)
    # Keep rolling summary bounded so it never dominates the context window.
    if len(joined) > 2_000:
        joined = "...\n" + joined[-1_996:]
    return joined


@dataclass
class SessionMessage:
    role: str
    content: str
    seq: int = 0
    created_at: int = 0


@dataclass
class SessionState:
    session_id: str
    summary: str = ""
    messages: list[SessionMessage] = field(default_factory=list)


@dataclass
class MemoryEntry:
    id: str
    tenant_id: str
    namespace: str
    key: str
    content: str
    metadata: dict[str, Any] = field(default_factory=dict)
    importance: float = 0.5
    score: float = 0.0
    created_at: int = 0
    updated_at: int = 0


class MemoryStore(Protocol):
    async def get_session(
        self, tenant_id: str, session_id: str, *, limit: int = 20
    ) -> SessionState: ...

    async def append_session_messages(
        self,
        tenant_id: str,
        session_id: str,
        messages: list[tuple[str, str]],
        *,
        max_messages: int = 20,
    ) -> SessionState: ...

    async def clear_session(self, tenant_id: str, session_id: str) -> int: ...

    async def put_long_term(
        self,
        tenant_id: str,
        content: str,
        *,
        namespace: str = "default",
        key: str = "",
        metadata: dict[str, Any] | None = None,
        importance: float = 0.5,
    ) -> MemoryEntry: ...

    async def search_long_term(
        self,
        tenant_id: str,
        query: str,
        *,
        namespace: str = "default",
        top_k: int = 5,
        min_score: float | None = None,
    ) -> list[MemoryEntry]: ...

    async def delete_long_term(self, tenant_id: str, memory_id: str) -> bool: ...


class InMemoryMemoryStore:
    """Process-local tenant-isolated memory store for tests and DB-less dev."""

    def __init__(self) -> None:
        self._sessions: dict[tuple[str, str], SessionState] = {}
        self._long_term: dict[tuple[str, str], tuple[MemoryEntry, list[float], str]] = {}

    async def get_session(
        self, tenant_id: str, session_id: str, *, limit: int = 20
    ) -> SessionState:
        tid = _require_tenant(tenant_id)
        sid = session_id.strip()
        if not sid:
            raise ValueError("session_id is required")
        state = self._sessions.get((tid, sid))
        if state is None:
            return SessionState(session_id=sid, summary="", messages=[])
        msgs = state.messages[-max(1, limit) :]
        return SessionState(
            session_id=sid,
            summary=state.summary,
            messages=list(msgs),
        )

    async def append_session_messages(
        self,
        tenant_id: str,
        session_id: str,
        messages: list[tuple[str, str]],
        *,
        max_messages: int = 20,
    ) -> SessionState:
        tid = _require_tenant(tenant_id)
        sid = session_id.strip()
        if not sid:
            raise ValueError("session_id is required")
        state = self._sessions.setdefault(
            (tid, sid), SessionState(session_id=sid, summary="", messages=[])
        )
        now = int(time.time())
        next_seq = (state.messages[-1].seq + 1) if state.messages else 1
        for role, content in messages:
            norm_role = "assistant" if role == "assistant" else "user"
            state.messages.append(
                SessionMessage(
                    role=norm_role,
                    content=str(content),
                    seq=next_seq,
                    created_at=now,
                )
            )
            next_seq += 1

        cap = max(2, max_messages)
        if len(state.messages) > cap:
            overflow = state.messages[:-cap]
            state.summary = _fold_session_summary(
                state.summary, [(m.role, m.content) for m in overflow]
            )
            state.messages = state.messages[-cap:]

        return SessionState(
            session_id=sid,
            summary=state.summary,
            messages=list(state.messages),
        )

    async def clear_session(self, tenant_id: str, session_id: str) -> int:
        tid = _require_tenant(tenant_id)
        state = self._sessions.pop((tid, session_id.strip()), None)
        return len(state.messages) if state else 0

    async def put_long_term(
        self,
        tenant_id: str,
        content: str,
        *,
        namespace: str = "default",
        key: str = "",
        metadata: dict[str, Any] | None = None,
        importance: float = 0.5,
    ) -> MemoryEntry:
        tid = _require_tenant(tenant_id)
        ns = (namespace or "default").strip() or "default"
        text = (content or "").strip()
        if not text:
            raise ValueError("memory content must not be empty")
        imp = max(0.0, min(1.0, float(importance)))
        now = int(time.time())
        mem_key = key.strip() or str(uuid.uuid4())
        vec = await asyncio.to_thread(embed_one, text)
        backend = backend_name()

        # Upsert when (tenant_id, namespace, key) already exists.
        existing_id: str | None = None
        existing_created = now
        for (t, mid), (entry, _, _) in self._long_term.items():
            if t == tid and entry.namespace == ns and entry.key == mem_key:
                existing_id = mid
                existing_created = entry.created_at
                break

        mem_id = existing_id or str(uuid.uuid4())
        entry = MemoryEntry(
            id=mem_id,
            tenant_id=tid,
            namespace=ns,
            key=mem_key,
            content=text,
            metadata=dict(metadata or {}),
            importance=imp,
            score=1.0,
            created_at=existing_created,
            updated_at=now,
        )
        self._long_term[(tid, mem_id)] = (entry, vec, backend)
        return entry

    async def search_long_term(
        self,
        tenant_id: str,
        query: str,
        *,
        namespace: str = "default",
        top_k: int = 5,
        min_score: float | None = None,
    ) -> list[MemoryEntry]:
        tid = _require_tenant(tenant_id)
        ns = (namespace or "default").strip() or "default"
        q = (query or "").strip()
        if not q:
            return []
        q_vec = await asyncio.to_thread(embed_one, q)
        backend = backend_name()
        scored: list[MemoryEntry] = []
        for (t, _mid), (entry, vec, row_backend) in self._long_term.items():
            if t != tid or entry.namespace != ns or row_backend != backend:
                continue
            vec_sim = _cosine_similarity(q_vec, vec)
            lex_sim = _lexical_overlap(q, entry.content)
            # Hybrid blend with slight importance boost.
            blended = 0.65 * max(0.0, vec_sim) + 0.35 * lex_sim + 0.05 * entry.importance
            if min_score is not None and blended < min_score:
                continue
            scored.append(
                MemoryEntry(
                    id=entry.id,
                    tenant_id=entry.tenant_id,
                    namespace=entry.namespace,
                    key=entry.key,
                    content=entry.content,
                    metadata=dict(entry.metadata),
                    importance=entry.importance,
                    score=round(blended, 6),
                    created_at=entry.created_at,
                    updated_at=entry.updated_at,
                )
            )
        scored.sort(key=lambda item: (item.score, item.updated_at), reverse=True)
        return scored[: max(1, min(top_k, 50))]

    async def delete_long_term(self, tenant_id: str, memory_id: str) -> bool:
        tid = _require_tenant(tenant_id)
        return self._long_term.pop((tid, memory_id), None) is not None


class PostgresMemoryStore:
    """PostgreSQL + pgvector layered memory store with strict tenant RLS."""

    def __init__(self, pool: asyncpg.Pool) -> None:
        self._pool = pool

    @classmethod
    async def connect(cls, dsn: str) -> "PostgresMemoryStore":
        pool = await asyncpg.create_pool(dsn, min_size=1, max_size=5)
        store = cls(pool)
        await store.ensure_schema()
        return store

    async def close(self) -> None:
        await self._pool.close()

    async def ensure_schema(self) -> None:
        async with self._pool.acquire() as conn:
            await conn.execute("CREATE EXTENSION IF NOT EXISTS vector")
            await conn.execute(
                """
                CREATE TABLE IF NOT EXISTS af_agent_session_summaries (
                    tenant_id   TEXT NOT NULL,
                    session_id  TEXT NOT NULL,
                    summary     TEXT NOT NULL DEFAULT '',
                    updated_at  BIGINT NOT NULL,
                    PRIMARY KEY (tenant_id, session_id)
                )
                """
            )
            await conn.execute(
                """
                CREATE TABLE IF NOT EXISTS af_agent_session_memories (
                    id          TEXT PRIMARY KEY,
                    tenant_id   TEXT NOT NULL,
                    session_id  TEXT NOT NULL,
                    seq         INT  NOT NULL,
                    role        TEXT NOT NULL,
                    content     TEXT NOT NULL,
                    created_at  BIGINT NOT NULL
                )
                """
            )
            await conn.execute(
                f"""
                CREATE TABLE IF NOT EXISTS af_agent_long_term_memories (
                    id            TEXT PRIMARY KEY,
                    tenant_id     TEXT NOT NULL,
                    namespace     TEXT NOT NULL,
                    mem_key       TEXT NOT NULL,
                    content       TEXT NOT NULL,
                    metadata_json JSONB NOT NULL DEFAULT '{{}}'::jsonb,
                    importance    DOUBLE PRECISION NOT NULL DEFAULT 0.5,
                    embedding     VECTOR({EMBED_DIM}) NOT NULL,
                    embed_backend TEXT NOT NULL,
                    created_at    BIGINT NOT NULL,
                    updated_at    BIGINT NOT NULL,
                    UNIQUE (tenant_id, namespace, mem_key)
                )
                """
            )
            for table in (
                "af_agent_session_summaries",
                "af_agent_session_memories",
                "af_agent_long_term_memories",
            ):
                await conn.execute(f"ALTER TABLE {table} ENABLE ROW LEVEL SECURITY")
                await conn.execute(
                    f"""
                    DO $$
                    BEGIN
                        IF NOT EXISTS (
                            SELECT 1
                            FROM pg_policies
                            WHERE schemaname = 'public'
                              AND tablename = '{table}'
                              AND policyname = 'tenant_isolation'
                        ) THEN
                            CREATE POLICY tenant_isolation ON {table}
                                USING (
                                    tenant_id = NULLIF(
                                        current_setting('app.tenant_id', true), ''
                                    )
                                )
                                WITH CHECK (
                                    tenant_id = NULLIF(
                                        current_setting('app.tenant_id', true), ''
                                    )
                                );
                        END IF;
                    EXCEPTION
                        WHEN duplicate_object THEN NULL;
                    END
                    $$
                    """
                )
            await conn.execute(
                "CREATE INDEX IF NOT EXISTS af_agent_session_memories_lookup_idx "
                "ON af_agent_session_memories (tenant_id, session_id, seq)"
            )
            await conn.execute(
                "CREATE INDEX IF NOT EXISTS af_agent_long_term_ns_idx "
                "ON af_agent_long_term_memories (tenant_id, namespace)"
            )
            await conn.execute(
                "CREATE INDEX IF NOT EXISTS af_agent_long_term_hnsw "
                "ON af_agent_long_term_memories USING hnsw (embedding vector_cosine_ops)"
            )

    async def get_session(
        self, tenant_id: str, session_id: str, *, limit: int = 20
    ) -> SessionState:
        tid = _require_tenant(tenant_id)
        sid = session_id.strip()
        if not sid:
            raise ValueError("session_id is required")
        async with self._pool.acquire() as conn:
            async with conn.transaction():
                await conn.execute("SELECT set_config('app.tenant_id', $1, true)", tid)
                summary_row = await conn.fetchrow(
                    "SELECT summary FROM af_agent_session_summaries "
                    "WHERE tenant_id = $1 AND session_id = $2",
                    tid,
                    sid,
                )
                rows = await conn.fetch(
                    """
                    SELECT role, content, seq, created_at
                    FROM (
                        SELECT role, content, seq, created_at
                        FROM af_agent_session_memories
                        WHERE tenant_id = $1 AND session_id = $2
                        ORDER BY seq DESC
                        LIMIT $3
                    ) sub
                    ORDER BY seq ASC
                    """,
                    tid,
                    sid,
                    max(1, limit),
                )
        return SessionState(
            session_id=sid,
            summary=summary_row["summary"] if summary_row else "",
            messages=[
                SessionMessage(
                    role=r["role"],
                    content=r["content"],
                    seq=int(r["seq"]),
                    created_at=int(r["created_at"]),
                )
                for r in rows
            ],
        )

    async def append_session_messages(
        self,
        tenant_id: str,
        session_id: str,
        messages: list[tuple[str, str]],
        *,
        max_messages: int = 20,
    ) -> SessionState:
        tid = _require_tenant(tenant_id)
        sid = session_id.strip()
        if not sid:
            raise ValueError("session_id is required")
        now = int(time.time())
        cap = max(2, max_messages)

        async with self._pool.acquire() as conn:
            async with conn.transaction():
                await conn.execute("SELECT set_config('app.tenant_id', $1, true)", tid)
                max_seq = await conn.fetchval(
                    "SELECT COALESCE(MAX(seq), 0) FROM af_agent_session_memories "
                    "WHERE tenant_id = $1 AND session_id = $2",
                    tid,
                    sid,
                )
                seq = int(max_seq or 0)
                for role, content in messages:
                    seq += 1
                    norm_role = "assistant" if role == "assistant" else "user"
                    await conn.execute(
                        """
                        INSERT INTO af_agent_session_memories
                            (id, tenant_id, session_id, seq, role, content, created_at)
                        VALUES ($1, $2, $3, $4, $5, $6, $7)
                        """,
                        str(uuid.uuid4()),
                        tid,
                        sid,
                        seq,
                        norm_role,
                        str(content),
                        now,
                    )

                all_rows = await conn.fetch(
                    """
                    SELECT id, role, content, seq, created_at
                    FROM af_agent_session_memories
                    WHERE tenant_id = $1 AND session_id = $2
                    ORDER BY seq ASC
                    """,
                    tid,
                    sid,
                )
                summary_row = await conn.fetchrow(
                    "SELECT summary FROM af_agent_session_summaries "
                    "WHERE tenant_id = $1 AND session_id = $2",
                    tid,
                    sid,
                )
                summary = summary_row["summary"] if summary_row else ""
                if len(all_rows) > cap:
                    overflow = all_rows[:-cap]
                    summary = _fold_session_summary(
                        summary, [(r["role"], r["content"]) for r in overflow]
                    )
                    drop_ids = [r["id"] for r in overflow]
                    await conn.execute(
                        "DELETE FROM af_agent_session_memories "
                        "WHERE tenant_id = $1 AND id = ANY($2::text[])",
                        tid,
                        drop_ids,
                    )
                    await conn.execute(
                        """
                        INSERT INTO af_agent_session_summaries
                            (tenant_id, session_id, summary, updated_at)
                        VALUES ($1, $2, $3, $4)
                        ON CONFLICT (tenant_id, session_id) DO UPDATE SET
                            summary = EXCLUDED.summary,
                            updated_at = EXCLUDED.updated_at
                        """,
                        tid,
                        sid,
                        summary,
                        now,
                    )
                    kept = all_rows[-cap:]
                else:
                    kept = all_rows

        return SessionState(
            session_id=sid,
            summary=summary,
            messages=[
                SessionMessage(
                    role=r["role"],
                    content=r["content"],
                    seq=int(r["seq"]),
                    created_at=int(r["created_at"]),
                )
                for r in kept
            ],
        )

    async def clear_session(self, tenant_id: str, session_id: str) -> int:
        tid = _require_tenant(tenant_id)
        sid = session_id.strip()
        async with self._pool.acquire() as conn:
            async with conn.transaction():
                await conn.execute("SELECT set_config('app.tenant_id', $1, true)", tid)
                res = await conn.execute(
                    "DELETE FROM af_agent_session_memories "
                    "WHERE tenant_id = $1 AND session_id = $2",
                    tid,
                    sid,
                )
                await conn.execute(
                    "DELETE FROM af_agent_session_summaries "
                    "WHERE tenant_id = $1 AND session_id = $2",
                    tid,
                    sid,
                )
        parts = res.split()
        return int(parts[-1]) if parts and parts[-1].isdigit() else 0

    async def put_long_term(
        self,
        tenant_id: str,
        content: str,
        *,
        namespace: str = "default",
        key: str = "",
        metadata: dict[str, Any] | None = None,
        importance: float = 0.5,
    ) -> MemoryEntry:
        tid = _require_tenant(tenant_id)
        ns = (namespace or "default").strip() or "default"
        text = (content or "").strip()
        if not text:
            raise ValueError("memory content must not be empty")
        imp = max(0.0, min(1.0, float(importance)))
        mem_key = key.strip() or str(uuid.uuid4())
        vec = await asyncio.to_thread(embed_one, text)
        backend = backend_name()
        now = int(time.time())
        meta_json = json.dumps(metadata or {})

        async with self._pool.acquire() as conn:
            async with conn.transaction():
                await conn.execute("SELECT set_config('app.tenant_id', $1, true)", tid)
                row = await conn.fetchrow(
                    """
                    INSERT INTO af_agent_long_term_memories
                        (id, tenant_id, namespace, mem_key, content, metadata_json,
                         importance, embedding, embed_backend, created_at, updated_at)
                    VALUES ($1, $2, $3, $4, $5, $6::jsonb, $7, $8::vector, $9, $10, $10)
                    ON CONFLICT (tenant_id, namespace, mem_key) DO UPDATE SET
                        content = EXCLUDED.content,
                        metadata_json = EXCLUDED.metadata_json,
                        importance = EXCLUDED.importance,
                        embedding = EXCLUDED.embedding,
                        embed_backend = EXCLUDED.embed_backend,
                        updated_at = EXCLUDED.updated_at
                    RETURNING id, created_at, updated_at
                    """,
                    str(uuid.uuid4()),
                    tid,
                    ns,
                    mem_key,
                    text,
                    meta_json,
                    imp,
                    _vec_literal(vec),
                    backend,
                    now,
                )
        return MemoryEntry(
            id=row["id"],
            tenant_id=tid,
            namespace=ns,
            key=mem_key,
            content=text,
            metadata=dict(metadata or {}),
            importance=imp,
            score=1.0,
            created_at=int(row["created_at"]),
            updated_at=int(row["updated_at"]),
        )

    async def search_long_term(
        self,
        tenant_id: str,
        query: str,
        *,
        namespace: str = "default",
        top_k: int = 5,
        min_score: float | None = None,
    ) -> list[MemoryEntry]:
        tid = _require_tenant(tenant_id)
        ns = (namespace or "default").strip() or "default"
        q = (query or "").strip()
        if not q:
            return []
        q_vec = await asyncio.to_thread(embed_one, q)
        backend = backend_name()
        limit = max(1, min(top_k, 50))
        candidate_limit = max(limit * 3, 20)

        async with self._pool.acquire() as conn:
            async with conn.transaction():
                await conn.execute("SELECT set_config('app.tenant_id', $1, true)", tid)
                rows = await conn.fetch(
                    """
                    SELECT id, tenant_id, namespace, mem_key, content, metadata_json,
                           importance, created_at, updated_at,
                           (1.0 - (embedding <=> $3::vector)) AS vec_score
                    FROM af_agent_long_term_memories
                    WHERE tenant_id = $1
                      AND namespace = $2
                      AND embed_backend = $4
                    ORDER BY embedding <=> $3::vector ASC
                    LIMIT $5
                    """,
                    tid,
                    ns,
                    _vec_literal(q_vec),
                    backend,
                    candidate_limit,
                )

        scored: list[MemoryEntry] = []
        for r in rows:
            vec_sim = float(r["vec_score"] or 0.0)
            lex_sim = _lexical_overlap(q, r["content"])
            imp = float(r["importance"] or 0.5)
            blended = 0.65 * max(0.0, vec_sim) + 0.35 * lex_sim + 0.05 * imp
            if min_score is not None and blended < min_score:
                continue
            meta = r["metadata_json"]
            if isinstance(meta, str):
                try:
                    meta = json.loads(meta)
                except json.JSONDecodeError:
                    meta = {}
            scored.append(
                MemoryEntry(
                    id=r["id"],
                    tenant_id=r["tenant_id"],
                    namespace=r["namespace"],
                    key=r["mem_key"],
                    content=r["content"],
                    metadata=meta if isinstance(meta, dict) else {},
                    importance=imp,
                    score=round(blended, 6),
                    created_at=int(r["created_at"]),
                    updated_at=int(r["updated_at"]),
                )
            )
        scored.sort(key=lambda item: (item.score, item.updated_at), reverse=True)
        return scored[:limit]

    async def delete_long_term(self, tenant_id: str, memory_id: str) -> bool:
        tid = _require_tenant(tenant_id)
        async with self._pool.acquire() as conn:
            async with conn.transaction():
                await conn.execute("SELECT set_config('app.tenant_id', $1, true)", tid)
                res = await conn.execute(
                    "DELETE FROM af_agent_long_term_memories "
                    "WHERE tenant_id = $1 AND id = $2",
                    tid,
                    memory_id,
                )
        parts = res.split()
        return bool(parts and parts[-1].isdigit() and int(parts[-1]) > 0)
