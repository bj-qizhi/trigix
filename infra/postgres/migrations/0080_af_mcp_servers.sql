-- Copyright © 2026 北京祺智科技有限公司. All rights reserved.
-- https://www.qzso.com/ · managecode@gmail.com

-- Tenant-scoped registry of managed MCP (Model Context Protocol) servers.
-- Credentials are referenced by name only (`credential_name`) and resolved
-- transiently in-memory when building runtime execution graphs; plaintext
-- secrets are never stored in this table.

CREATE TABLE IF NOT EXISTS af_mcp_servers (
    id                 TEXT PRIMARY KEY,
    tenant_id          TEXT NOT NULL,
    slug               TEXT NOT NULL,
    label              TEXT NOT NULL,
    description        TEXT NOT NULL DEFAULT '',
    url                TEXT NOT NULL,
    auth_header        TEXT,
    auth_scheme        TEXT,
    credential_name    TEXT,
    tool_allowlist     JSONB NOT NULL DEFAULT '[]'::jsonb,
    permissions        JSONB NOT NULL DEFAULT '["mcp:call"]'::jsonb,
    requires_approval  BOOLEAN NOT NULL DEFAULT FALSE,
    timeout_seconds    DOUBLE PRECISION NOT NULL DEFAULT 20.0,
    enabled            BOOLEAN NOT NULL DEFAULT TRUE,
    created_at         BIGINT NOT NULL,
    updated_at         BIGINT NOT NULL,
    UNIQUE (tenant_id, slug)
);

CREATE INDEX IF NOT EXISTS idx_af_mcp_servers_tenant ON af_mcp_servers (tenant_id);

ALTER TABLE af_mcp_servers ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON af_mcp_servers
    USING (tenant_id = NULLIF(current_setting('app.tenant_id', true), ''))
    WITH CHECK (tenant_id = NULLIF(current_setting('app.tenant_id', true), ''));
