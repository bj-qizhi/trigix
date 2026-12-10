# Copyright © 2026 北京祺智科技有限公司. All rights reserved.
# https://www.qzso.com/ · managecode@gmail.com

"""FastAPI router for tenant-isolated Skill / Capability version governance."""

from __future__ import annotations

import os
from typing import Any

from fastapi import APIRouter, HTTPException, Query
from pydantic import BaseModel, Field

from .registry import (
    InMemorySkillRegistry,
    PostgresSkillRegistry,
    SkillManifest,
    SkillRegistry,
)

router = APIRouter(prefix="/v1/skills", tags=["skills"])

_registry: SkillRegistry | None = None


async def get_skill_registry() -> SkillRegistry:
    global _registry
    if _registry is not None:
        return _registry
    dsn = os.environ.get("DATABASE_URL", "").strip()
    if dsn:
        try:
            _registry = await PostgresSkillRegistry.connect(dsn)
            return _registry
        except Exception:
            pass
    _registry = InMemorySkillRegistry()
    return _registry


def set_skill_registry(registry: SkillRegistry | None) -> None:
    """Test seam for injecting an isolated skill registry."""
    global _registry
    _registry = registry


class RegisterSkillRequest(BaseModel):
    tenant_id: str
    name: str
    version: str
    description: str
    instructions: str
    type: str = "agent-skill"
    author: str = "internal"
    permissions: list[str] = Field(default_factory=list)
    tools: list[str] = Field(default_factory=list)
    inputs: dict[str, Any] = Field(default_factory=dict)
    outputs: dict[str, Any] = Field(default_factory=dict)
    tags: list[str] = Field(default_factory=list)
    activate: bool = True


class SkillOut(BaseModel):
    tenant_id: str
    name: str
    version: str
    type: str
    author: str
    description: str
    instructions: str
    permissions: list[str]
    tools: list[str]
    inputs: dict[str, Any]
    outputs: dict[str, Any]
    tags: list[str]
    status: str
    is_active: bool
    created_at: int


def _to_out(s: SkillManifest) -> SkillOut:
    return SkillOut(
        tenant_id=s.tenant_id,
        name=s.name,
        version=s.version,
        type=s.kind,
        author=s.author,
        description=s.description,
        instructions=s.instructions,
        permissions=list(s.permissions),
        tools=list(s.tools),
        inputs=dict(s.inputs),
        outputs=dict(s.outputs),
        tags=list(s.tags),
        status=s.status,
        is_active=s.is_active,
        created_at=s.created_at,
    )


@router.post("", response_model=SkillOut, status_code=201)
async def register_skill(req: RegisterSkillRequest) -> SkillOut:
    reg = await get_skill_registry()
    try:
        stored = await reg.register(
            SkillManifest(
                tenant_id=req.tenant_id,
                name=req.name,
                version=req.version,
                description=req.description,
                instructions=req.instructions,
                kind=req.type,
                author=req.author,
                permissions=req.permissions,
                tools=req.tools,
                inputs=req.inputs,
                outputs=req.outputs,
                tags=req.tags,
            ),
            activate=req.activate,
        )
    except ValueError as exc:
        status = 409 if "already exists" in str(exc) else 400
        raise HTTPException(status_code=status, detail=str(exc)) from exc
    return _to_out(stored)


@router.get("", response_model=list[SkillOut])
async def list_skills(
    tenant_id: str = Query(..., min_length=1),
    name: str | None = Query(default=None),
    include_deprecated: bool = Query(default=False),
) -> list[SkillOut]:
    reg = await get_skill_registry()
    try:
        items = await reg.list_skills(
            tenant_id, name=name, include_deprecated=include_deprecated
        )
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc
    return [_to_out(s) for s in items]


@router.get("/{name}", response_model=SkillOut)
async def get_skill(
    name: str,
    tenant_id: str = Query(..., min_length=1),
    version: str | None = Query(default=None),
) -> SkillOut:
    reg = await get_skill_registry()
    skill = await reg.get_skill(tenant_id, name, version=version)
    if skill is None:
        raise HTTPException(status_code=404, detail="SkillNotFound")
    return _to_out(skill)


@router.post("/{name}/versions/{version}/activate", response_model=SkillOut)
async def activate_skill_version(
    name: str,
    version: str,
    tenant_id: str = Query(..., min_length=1),
) -> SkillOut:
    reg = await get_skill_registry()
    updated = await reg.activate_version(tenant_id, name, version)
    if updated is None:
        raise HTTPException(status_code=404, detail="SkillNotFound")
    return _to_out(updated)


@router.post("/{name}/versions/{version}/deprecate", response_model=SkillOut)
async def deprecate_skill_version(
    name: str,
    version: str,
    tenant_id: str = Query(..., min_length=1),
) -> SkillOut:
    reg = await get_skill_registry()
    updated = await reg.deprecate_version(tenant_id, name, version)
    if updated is None:
        raise HTTPException(status_code=404, detail="SkillNotFound")
    return _to_out(updated)


@router.delete("/{name}/versions/{version}")
async def delete_skill_version(
    name: str,
    version: str,
    tenant_id: str = Query(..., min_length=1),
) -> dict[str, Any]:
    reg = await get_skill_registry()
    deleted = await reg.delete_version(tenant_id, name, version)
    if not deleted:
        raise HTTPException(status_code=404, detail="SkillNotFound")
    return {"ok": True, "deleted": True}
