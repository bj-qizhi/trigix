# Copyright © 2026 北京祺智科技有限公司. All rights reserved.
# https://www.qzso.com/ · managecode@gmail.com

"""Runtime Skill / Capability registry with semver governance, progressive
disclosure, and PostgreSQL Row Level Security.

Aligned with `templates/capability/manifest.yaml`:
  name, type, version, author, permissions, inputs, outputs
extended with runtime Agent guidance:
  description, instructions, tools, tags, status, is_active.
"""

from __future__ import annotations

import json
import re
import time
from dataclasses import dataclass, field
from typing import Any, Protocol

import asyncpg

from ..agent.tools import Tool

_SKILL_NAME_RE = re.compile(r"^[a-z0-9][a-z0-9_-]{0,63}$")
_SEMVER_RE = re.compile(r"^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$")


def _require_tenant(tenant_id: str) -> str:
    cleaned = (tenant_id or "").strip()
    if not cleaned:
        raise ValueError("tenant_id is required")
    return cleaned


def _validate_name(name: str) -> str:
    cleaned = (name or "").strip()
    if not _SKILL_NAME_RE.match(cleaned):
        raise ValueError(
            "skill name must match ^[a-z0-9][a-z0-9_-]{0,63}$"
        )
    return cleaned


def _validate_version(version: str) -> str:
    cleaned = (version or "").strip()
    if not _SEMVER_RE.match(cleaned):
        raise ValueError("skill version must be semantic version (e.g. 1.0.0)")
    return cleaned


def _semver_key(version: str) -> tuple[int, int, int, str]:
    core, _, pre = version.partition("-")
    parts = core.split(".")
    return (int(parts[0]), int(parts[1]), int(parts[2]), pre)


@dataclass
class SkillManifest:
    tenant_id: str
    name: str
    version: str
    description: str
    instructions: str
    kind: str = "agent-skill"
    author: str = "internal"
    permissions: list[str] = field(default_factory=list)
    tools: list[str] = field(default_factory=list)
    inputs: dict[str, Any] = field(default_factory=dict)
    outputs: dict[str, Any] = field(default_factory=dict)
    tags: list[str] = field(default_factory=list)
    status: str = "active"  # "active" | "deprecated"
    is_active: bool = True
    created_at: int = 0

    def to_catalog_line(self) -> str:
        perms = f" [permissions: {', '.join(self.permissions)}]" if self.permissions else ""
        return f"- {self.name}@{self.version}: {self.description}{perms}"

    def to_loaded_payload(self) -> dict[str, Any]:
        return {
            "name": self.name,
            "version": self.version,
            "type": self.kind,
            "author": self.author,
            "description": self.description,
            "instructions": self.instructions,
            "permissions": list(self.permissions),
            "tools": list(self.tools),
            "inputs": dict(self.inputs),
            "outputs": dict(self.outputs),
            "tags": list(self.tags),
            "status": self.status,
        }


class SkillRegistry(Protocol):
    async def register(
        self, manifest: SkillManifest, *, activate: bool = True
    ) -> SkillManifest: ...

    async def list_skills(
        self, tenant_id: str, *, name: str | None = None, include_deprecated: bool = False
    ) -> list[SkillManifest]: ...

    async def get_skill(
        self, tenant_id: str, name: str, *, version: str | None = None
    ) -> SkillManifest | None: ...

    async def activate_version(
        self, tenant_id: str, name: str, version: str
    ) -> SkillManifest | None: ...

    async def deprecate_version(
        self, tenant_id: str, name: str, version: str
    ) -> SkillManifest | None: ...

    async def delete_version(
        self, tenant_id: str, name: str, version: str
    ) -> bool: ...


class InMemorySkillRegistry:
    """Process-local tenant-isolated Skill registry for tests and DB-less dev."""

    def __init__(self) -> None:
        self._skills: dict[tuple[str, str, str], SkillManifest] = {}

    async def register(
        self, manifest: SkillManifest, *, activate: bool = True
    ) -> SkillManifest:
        tid = _require_tenant(manifest.tenant_id)
        name = _validate_name(manifest.name)
        version = _validate_version(manifest.version)
        if not (manifest.description or "").strip():
            raise ValueError("skill description is required")
        if not (manifest.instructions or "").strip():
            raise ValueError("skill instructions are required")

        key = (tid, name, version)
        if key in self._skills:
            raise ValueError(f"skill {name}@{version} already exists; bump version")

        if activate:
            for (t, n, _v), existing in self._skills.items():
                if t == tid and n == name:
                    existing.is_active = False

        stored = SkillManifest(
            tenant_id=tid,
            name=name,
            version=version,
            description=manifest.description.strip(),
            instructions=manifest.instructions.strip(),
            kind=(manifest.kind or "agent-skill").strip(),
            author=(manifest.author or "internal").strip(),
            permissions=list(manifest.permissions),
            tools=list(manifest.tools),
            inputs=dict(manifest.inputs),
            outputs=dict(manifest.outputs),
            tags=list(manifest.tags),
            status="active",
            is_active=activate,
            created_at=int(time.time()),
        )
        self._skills[key] = stored
        return stored

    async def list_skills(
        self, tenant_id: str, *, name: str | None = None, include_deprecated: bool = False
    ) -> list[SkillManifest]:
        tid = _require_tenant(tenant_id)
        items = [
            s
            for (t, n, _v), s in self._skills.items()
            if t == tid
            and (name is None or n == name)
            and (include_deprecated or s.status != "deprecated")
        ]
        items.sort(key=lambda s: (s.name, _semver_key(s.version)), reverse=False)
        return items

    async def get_skill(
        self, tenant_id: str, name: str, *, version: str | None = None
    ) -> SkillManifest | None:
        tid = _require_tenant(tenant_id)
        if version:
            return self._skills.get((tid, name, version.strip()))
        candidates = [
            s
            for (t, n, _v), s in self._skills.items()
            if t == tid and n == name and s.status != "deprecated"
        ]
        if not candidates:
            return None
        active = [s for s in candidates if s.is_active]
        if active:
            return active[0]
        candidates.sort(key=lambda s: _semver_key(s.version), reverse=True)
        return candidates[0]

    async def activate_version(
        self, tenant_id: str, name: str, version: str
    ) -> SkillManifest | None:
        tid = _require_tenant(tenant_id)
        target = self._skills.get((tid, name, version))
        if target is None:
            return None
        for (t, n, _v), existing in self._skills.items():
            if t == tid and n == name:
                existing.is_active = False
        target.status = "active"
        target.is_active = True
        return target

    async def deprecate_version(
        self, tenant_id: str, name: str, version: str
    ) -> SkillManifest | None:
        tid = _require_tenant(tenant_id)
        target = self._skills.get((tid, name, version))
        if target is None:
            return None
        target.status = "deprecated"
        target.is_active = False
        return target

    async def delete_version(
        self, tenant_id: str, name: str, version: str
    ) -> bool:
        tid = _require_tenant(tenant_id)
        return self._skills.pop((tid, name, version), None) is not None


class PostgresSkillRegistry:
    """PostgreSQL-backed Skill registry with tenant Row Level Security."""

    def __init__(self, pool: asyncpg.Pool) -> None:
        self._pool = pool

    @classmethod
    async def connect(cls, dsn: str) -> "PostgresSkillRegistry":
        pool = await asyncpg.create_pool(dsn, min_size=1, max_size=5)
        reg = cls(pool)
        await reg.ensure_schema()
        return reg

    async def ensure_schema(self) -> None:
        async with self._pool.acquire() as conn:
            await conn.execute(
                """
                CREATE TABLE IF NOT EXISTS af_agent_skills (
                    tenant_id     TEXT NOT NULL,
                    name          TEXT NOT NULL,
                    version       TEXT NOT NULL,
                    kind          TEXT NOT NULL DEFAULT 'agent-skill',
                    author        TEXT NOT NULL DEFAULT 'internal',
                    description   TEXT NOT NULL,
                    instructions  TEXT NOT NULL,
                    permissions   JSONB NOT NULL DEFAULT '[]'::jsonb,
                    tools         JSONB NOT NULL DEFAULT '[]'::jsonb,
                    inputs        JSONB NOT NULL DEFAULT '{}'::jsonb,
                    outputs       JSONB NOT NULL DEFAULT '{}'::jsonb,
                    tags          JSONB NOT NULL DEFAULT '[]'::jsonb,
                    status        TEXT NOT NULL DEFAULT 'active',
                    is_active     BOOLEAN NOT NULL DEFAULT TRUE,
                    created_at    BIGINT NOT NULL,
                    PRIMARY KEY (tenant_id, name, version)
                )
                """
            )
            await conn.execute("ALTER TABLE af_agent_skills ENABLE ROW LEVEL SECURITY")
            await conn.execute(
                """
                DO $$
                BEGIN
                    IF NOT EXISTS (
                        SELECT 1 FROM pg_policies
                        WHERE schemaname = 'public'
                          AND tablename = 'af_agent_skills'
                          AND policyname = 'tenant_isolation'
                    ) THEN
                        CREATE POLICY tenant_isolation ON af_agent_skills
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

    @staticmethod
    def _row_to_manifest(row: Any) -> SkillManifest:
        def _jload(val: Any, default: Any) -> Any:
            if isinstance(val, str):
                try:
                    return json.loads(val)
                except json.JSONDecodeError:
                    return default
            return val if val is not None else default

        return SkillManifest(
            tenant_id=row["tenant_id"],
            name=row["name"],
            version=row["version"],
            kind=row["kind"],
            author=row["author"],
            description=row["description"],
            instructions=row["instructions"],
            permissions=list(_jload(row["permissions"], [])),
            tools=list(_jload(row["tools"], [])),
            inputs=dict(_jload(row["inputs"], {})),
            outputs=dict(_jload(row["outputs"], {})),
            tags=list(_jload(row["tags"], [])),
            status=row["status"],
            is_active=bool(row["is_active"]),
            created_at=int(row["created_at"]),
        )

    async def register(
        self, manifest: SkillManifest, *, activate: bool = True
    ) -> SkillManifest:
        tid = _require_tenant(manifest.tenant_id)
        name = _validate_name(manifest.name)
        version = _validate_version(manifest.version)
        if not (manifest.description or "").strip():
            raise ValueError("skill description is required")
        if not (manifest.instructions or "").strip():
            raise ValueError("skill instructions are required")
        now = int(time.time())

        async with self._pool.acquire() as conn:
            async with conn.transaction():
                await conn.execute("SELECT set_config('app.tenant_id', $1, true)", tid)
                exists = await conn.fetchval(
                    "SELECT 1 FROM af_agent_skills "
                    "WHERE tenant_id = $1 AND name = $2 AND version = $3",
                    tid,
                    name,
                    version,
                )
                if exists:
                    raise ValueError(f"skill {name}@{version} already exists; bump version")
                if activate:
                    await conn.execute(
                        "UPDATE af_agent_skills SET is_active = FALSE "
                        "WHERE tenant_id = $1 AND name = $2",
                        tid,
                        name,
                    )
                row = await conn.fetchrow(
                    """
                    INSERT INTO af_agent_skills
                        (tenant_id, name, version, kind, author, description, instructions,
                         permissions, tools, inputs, outputs, tags, status, is_active, created_at)
                    VALUES ($1, $2, $3, $4, $5, $6, $7, $8::jsonb, $9::jsonb,
                            $10::jsonb, $11::jsonb, $12::jsonb, 'active', $13, $14)
                    RETURNING *
                    """,
                    tid,
                    name,
                    version,
                    (manifest.kind or "agent-skill").strip(),
                    (manifest.author or "internal").strip(),
                    manifest.description.strip(),
                    manifest.instructions.strip(),
                    json.dumps(list(manifest.permissions)),
                    json.dumps(list(manifest.tools)),
                    json.dumps(dict(manifest.inputs)),
                    json.dumps(dict(manifest.outputs)),
                    json.dumps(list(manifest.tags)),
                    activate,
                    now,
                )
        return self._row_to_manifest(row)

    async def list_skills(
        self, tenant_id: str, *, name: str | None = None, include_deprecated: bool = False
    ) -> list[SkillManifest]:
        tid = _require_tenant(tenant_id)
        async with self._pool.acquire() as conn:
            async with conn.transaction():
                await conn.execute("SELECT set_config('app.tenant_id', $1, true)", tid)
                rows = await conn.fetch(
                    """
                    SELECT * FROM af_agent_skills
                    WHERE tenant_id = $1
                      AND ($2::text IS NULL OR name = $2)
                      AND ($3::boolean OR status <> 'deprecated')
                    ORDER BY name ASC, created_at ASC
                    """,
                    tid,
                    name,
                    include_deprecated,
                )
        return [self._row_to_manifest(r) for r in rows]

    async def get_skill(
        self, tenant_id: str, name: str, *, version: str | None = None
    ) -> SkillManifest | None:
        tid = _require_tenant(tenant_id)
        async with self._pool.acquire() as conn:
            async with conn.transaction():
                await conn.execute("SELECT set_config('app.tenant_id', $1, true)", tid)
                if version:
                    row = await conn.fetchrow(
                        "SELECT * FROM af_agent_skills "
                        "WHERE tenant_id = $1 AND name = $2 AND version = $3",
                        tid,
                        name,
                        version.strip(),
                    )
                else:
                    row = await conn.fetchrow(
                        """
                        SELECT * FROM af_agent_skills
                        WHERE tenant_id = $1 AND name = $2 AND status <> 'deprecated'
                        ORDER BY is_active DESC, created_at DESC
                        LIMIT 1
                        """,
                        tid,
                        name,
                    )
        return self._row_to_manifest(row) if row else None

    async def activate_version(
        self, tenant_id: str, name: str, version: str
    ) -> SkillManifest | None:
        tid = _require_tenant(tenant_id)
        async with self._pool.acquire() as conn:
            async with conn.transaction():
                await conn.execute("SELECT set_config('app.tenant_id', $1, true)", tid)
                exists = await conn.fetchval(
                    "SELECT 1 FROM af_agent_skills "
                    "WHERE tenant_id = $1 AND name = $2 AND version = $3",
                    tid,
                    name,
                    version,
                )
                if not exists:
                    return None
                await conn.execute(
                    "UPDATE af_agent_skills SET is_active = FALSE "
                    "WHERE tenant_id = $1 AND name = $2",
                    tid,
                    name,
                )
                row = await conn.fetchrow(
                    """
                    UPDATE af_agent_skills
                    SET is_active = TRUE, status = 'active'
                    WHERE tenant_id = $1 AND name = $2 AND version = $3
                    RETURNING *
                    """,
                    tid,
                    name,
                    version,
                )
        return self._row_to_manifest(row) if row else None

    async def deprecate_version(
        self, tenant_id: str, name: str, version: str
    ) -> SkillManifest | None:
        tid = _require_tenant(tenant_id)
        async with self._pool.acquire() as conn:
            async with conn.transaction():
                await conn.execute("SELECT set_config('app.tenant_id', $1, true)", tid)
                row = await conn.fetchrow(
                    """
                    UPDATE af_agent_skills
                    SET is_active = FALSE, status = 'deprecated'
                    WHERE tenant_id = $1 AND name = $2 AND version = $3
                    RETURNING *
                    """,
                    tid,
                    name,
                    version,
                )
        return self._row_to_manifest(row) if row else None

    async def delete_version(
        self, tenant_id: str, name: str, version: str
    ) -> bool:
        tid = _require_tenant(tenant_id)
        async with self._pool.acquire() as conn:
            async with conn.transaction():
                await conn.execute("SELECT set_config('app.tenant_id', $1, true)", tid)
                res = await conn.execute(
                    "DELETE FROM af_agent_skills "
                    "WHERE tenant_id = $1 AND name = $2 AND version = $3",
                    tid,
                    name,
                    version,
                )
        parts = res.split()
        return bool(parts and parts[-1].isdigit() and int(parts[-1]) > 0)


def format_skill_catalog(skills: list[SkillManifest]) -> str:
    """Level-1 progressive disclosure: compact skill catalog without full bodies."""
    # Deduplicate to the active (or latest) version per skill name.
    chosen: dict[str, SkillManifest] = {}
    for skill in skills:
        if skill.status == "deprecated":
            continue
        prev = chosen.get(skill.name)
        if prev is None or skill.is_active or (
            not prev.is_active and _semver_key(skill.version) > _semver_key(prev.version)
        ):
            chosen[skill.name] = skill
    if not chosen:
        return ""
    lines = [chosen[name].to_catalog_line() for name in sorted(chosen)]
    return (
        "<available_skills>\n"
        "Call `skill_load(name, version?)` to load full instructions for a skill only when needed.\n"
        + "\n".join(lines)
        + "\n</available_skills>"
    )


def skill_load_tool(registry: SkillRegistry, tenant_id: str) -> Tool:
    """Level-2 progressive disclosure tool: loads a skill's full instructions
    on demand within the authenticated tenant scope."""
    bound_tenant = (tenant_id or "").strip()

    async def _run(args: dict) -> str:
        if not bound_tenant:
            return "error: skill_load requires authenticated tenant_id"
        name = str(args.get("name") or "").strip()
        version = str(args.get("version") or "").strip() or None
        if not name:
            return "error: 'name' is required"
        skill = await registry.get_skill(bound_tenant, name, version=version)
        if skill is None:
            return f"error: skill '{name}' not found"
        return json.dumps(skill.to_loaded_payload(), ensure_ascii=False)

    return Tool(
        name="skill_load",
        description=(
            "Load the full instructions, inputs, outputs, and tool guidance of a "
            "registered Capability/Skill by name (and optional semantic version)."
        ),
        input_schema={
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "Skill name from <available_skills>."},
                "version": {"type": "string", "description": "Optional pinned version (e.g. 1.0.0)."},
            },
            "required": ["name"],
        },
        run=_run,
        source="skill",
        permissions=("skill:read",),
    )
