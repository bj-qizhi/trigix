// Copyright © 2026 北京祺智科技有限公司. All rights reserved.
// https://www.qzso.com/ · managecode@gmail.com

//! Tenant-scoped registry of managed MCP (Model Context Protocol) servers.
//!
//! Each registered MCP server stores its endpoint URL, governance policy
//! (`tool_allowlist`, `permissions`, `requires_approval`, `timeout_seconds`),
//! and an optional reference to a tenant `Credential` (`credential_name`).
//! Plaintext secrets are never persisted in `af_mcp_servers` or in workflow
//! definitions. Instead, Agent nodes reference registered servers via
//! `mcp_server_refs: ["<slug>"]`, and `expand_mcp_server_refs_in_graph`
//! expands them into transient `runtime_graph` `mcp_servers` entries (with
//! `{{credential.<name>}}` header templates and `mcp_allow_hosts` hostnames)
//! immediately before transient credential resolution.

use axum::http::header::HeaderName;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::HashSet;
use std::sync::RwLock;

pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpServerDef {
    pub id: String,
    pub tenant_id: String,
    pub slug: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_header: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_scheme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_name: Option<String>,
    #[serde(default)]
    pub tool_allowlist: Vec<String>,
    #[serde(default = "default_permissions")]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub requires_approval: bool,
    #[serde(default = "default_timeout_seconds")]
    pub timeout_seconds: f64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

fn default_permissions() -> Vec<String> {
    vec!["mcp:call".to_string()]
}

fn default_timeout_seconds() -> f64 {
    20.0
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertMcpServerInput {
    pub slug: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    pub url: String,
    #[serde(default)]
    pub auth_header: Option<String>,
    #[serde(default)]
    pub auth_scheme: Option<String>,
    #[serde(default)]
    pub credential_name: Option<String>,
    #[serde(default)]
    pub tool_allowlist: Vec<String>,
    #[serde(default)]
    pub permissions: Option<Vec<String>>,
    #[serde(default)]
    pub requires_approval: bool,
    #[serde(default)]
    pub timeout_seconds: Option<f64>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

/// Validate and normalize an incoming MCP server definition before persistence.
pub fn validate_and_build(
    tenant_id: &str,
    input: UpsertMcpServerInput,
) -> Result<McpServerDef, String> {
    let slug = input.slug.trim().to_lowercase();
    if slug.is_empty()
        || slug.len() > 64
        || !slug
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        || !slug
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(
            "slug must be 1-64 chars, start with alphanumeric, and contain only [a-z0-9_-]"
                .to_string(),
        );
    }

    let label = input.label.trim().to_string();
    if label.is_empty() || label.len() > 128 {
        return Err("label must be 1-128 characters".to_string());
    }

    let url_str = input.url.trim().to_string();
    let parsed_url =
        reqwest::Url::parse(&url_str).map_err(|_| "url must be a valid http(s) URL".to_string())?;
    if !matches!(parsed_url.scheme(), "http" | "https") {
        return Err("url scheme must be http or https".to_string());
    }
    if parsed_url.host_str().is_none_or(|h| h.is_empty()) {
        return Err("url must include a valid host".to_string());
    }
    if !parsed_url.username().is_empty() || parsed_url.password().is_some() {
        return Err(
            "url must not contain embedded userinfo credentials; use credential_name instead"
                .to_string(),
        );
    }

    let auth_header = input
        .auth_header
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref h) = auth_header {
        if h.len() > 128 || HeaderName::from_bytes(h.as_bytes()).is_err() {
            return Err("auth_header must be a valid HTTP header name".to_string());
        }
    }

    let auth_scheme = input
        .auth_scheme
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref s) = auth_scheme {
        if s.len() > 32 || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("auth_scheme must be a single token without whitespace".to_string());
        }
    }

    let credential_name = input
        .credential_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref name) = credential_name {
        if name.len() > 128
            || name.contains("{{")
            || name.contains("}}")
            || name.chars().any(|c| c.is_control())
        {
            return Err("credential_name must be a valid credential identifier".to_string());
        }
    }

    let timeout_seconds = input
        .timeout_seconds
        .unwrap_or_else(default_timeout_seconds);
    if !timeout_seconds.is_finite() || !(1.0..=120.0).contains(&timeout_seconds) {
        return Err("timeout_seconds must be between 1 and 120".to_string());
    }

    let tool_allowlist: Vec<String> = input
        .tool_allowlist
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let permissions: Vec<String> = match input.permissions {
        Some(list) => {
            let cleaned: Vec<String> = list
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if cleaned.is_empty() {
                default_permissions()
            } else {
                cleaned
            }
        }
        None => default_permissions(),
    };

    let now = unix_now();
    Ok(McpServerDef {
        id: uuid::Uuid::new_v4().to_string(),
        tenant_id: tenant_id.to_string(),
        slug,
        label,
        description: input.description.trim().to_string(),
        url: url_str,
        auth_header,
        auth_scheme,
        credential_name,
        tool_allowlist,
        permissions,
        requires_approval: input.requires_approval,
        timeout_seconds,
        enabled: input.enabled,
        created_at: now,
        updated_at: now,
    })
}

#[derive(Default)]
pub struct MemoryMcpServerStore {
    rows: RwLock<Vec<McpServerDef>>,
}

impl MemoryMcpServerStore {
    pub async fn upsert(&self, mut def: McpServerDef) -> McpServerDef {
        let mut rows = self.rows.write().unwrap();
        if let Some(existing) = rows
            .iter()
            .find(|r| r.tenant_id == def.tenant_id && r.slug == def.slug)
        {
            def.id = existing.id.clone();
            def.created_at = existing.created_at;
        }
        rows.retain(|r| !(r.tenant_id == def.tenant_id && r.slug == def.slug));
        rows.push(def.clone());
        def
    }

    pub async fn list_by_tenant(&self, tenant_id: &str) -> Vec<McpServerDef> {
        let mut out: Vec<McpServerDef> = self
            .rows
            .read()
            .unwrap()
            .iter()
            .filter(|r| r.tenant_id == tenant_id)
            .cloned()
            .collect();
        out.sort_by(|a, b| a.slug.cmp(&b.slug));
        out
    }

    pub async fn get_by_slug(&self, tenant_id: &str, slug: &str) -> Option<McpServerDef> {
        let target = slug.trim().to_lowercase();
        self.rows
            .read()
            .unwrap()
            .iter()
            .find(|r| r.tenant_id == tenant_id && r.slug == target)
            .cloned()
    }

    pub async fn delete(&self, tenant_id: &str, id_or_slug: &str) -> bool {
        let mut rows = self.rows.write().unwrap();
        let before = rows.len();
        let lowered = id_or_slug.trim().to_lowercase();
        rows.retain(|r| !(r.tenant_id == tenant_id && (r.id == id_or_slug || r.slug == lowered)));
        rows.len() != before
    }
}

pub struct PostgresMcpServerStore {
    pool: PgPool,
}

async fn set_tenant_context(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT set_config('app.tenant_id', $1, true)")
        .bind(tenant_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct McpServerRow {
    id: String,
    tenant_id: String,
    slug: String,
    label: String,
    description: String,
    url: String,
    auth_header: Option<String>,
    auth_scheme: Option<String>,
    credential_name: Option<String>,
    tool_allowlist: serde_json::Value,
    permissions: serde_json::Value,
    requires_approval: bool,
    timeout_seconds: f64,
    enabled: bool,
    created_at: i64,
    updated_at: i64,
}

impl From<McpServerRow> for McpServerDef {
    fn from(r: McpServerRow) -> Self {
        let tool_allowlist = serde_json::from_value(r.tool_allowlist).unwrap_or_default();
        let permissions: Vec<String> = serde_json::from_value(r.permissions)
            .ok()
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(default_permissions);
        Self {
            id: r.id,
            tenant_id: r.tenant_id,
            slug: r.slug,
            label: r.label,
            description: r.description,
            url: r.url,
            auth_header: r.auth_header,
            auth_scheme: r.auth_scheme,
            credential_name: r.credential_name,
            tool_allowlist,
            permissions,
            requires_approval: r.requires_approval,
            timeout_seconds: r.timeout_seconds,
            enabled: r.enabled,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

impl PostgresMcpServerStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn upsert(&self, def: McpServerDef) -> McpServerDef {
        let Ok(mut tx) = self.pool.begin().await else {
            return def;
        };
        if set_tenant_context(&mut tx, &def.tenant_id).await.is_err() {
            return def;
        }
        let allowlist_json =
            serde_json::to_value(&def.tool_allowlist).unwrap_or_else(|_| serde_json::json!([]));
        let perms_json = serde_json::to_value(&def.permissions)
            .unwrap_or_else(|_| serde_json::json!(["mcp:call"]));
        let row = sqlx::query_as::<_, McpServerRow>(
            "INSERT INTO af_mcp_servers \
             (id, tenant_id, slug, label, description, url, auth_header, auth_scheme, \
              credential_name, tool_allowlist, permissions, requires_approval, \
              timeout_seconds, enabled, created_at, updated_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16) \
             ON CONFLICT (tenant_id, slug) DO UPDATE SET \
             label = EXCLUDED.label, \
             description = EXCLUDED.description, \
             url = EXCLUDED.url, \
             auth_header = EXCLUDED.auth_header, \
             auth_scheme = EXCLUDED.auth_scheme, \
             credential_name = EXCLUDED.credential_name, \
             tool_allowlist = EXCLUDED.tool_allowlist, \
             permissions = EXCLUDED.permissions, \
             requires_approval = EXCLUDED.requires_approval, \
             timeout_seconds = EXCLUDED.timeout_seconds, \
             enabled = EXCLUDED.enabled, \
             updated_at = EXCLUDED.updated_at \
             RETURNING id, tenant_id, slug, label, description, url, auth_header, auth_scheme, \
                       credential_name, tool_allowlist, permissions, requires_approval, \
                       timeout_seconds, enabled, created_at, updated_at",
        )
        .bind(&def.id)
        .bind(&def.tenant_id)
        .bind(&def.slug)
        .bind(&def.label)
        .bind(&def.description)
        .bind(&def.url)
        .bind(&def.auth_header)
        .bind(&def.auth_scheme)
        .bind(&def.credential_name)
        .bind(allowlist_json)
        .bind(perms_json)
        .bind(def.requires_approval)
        .bind(def.timeout_seconds)
        .bind(def.enabled)
        .bind(def.created_at)
        .bind(def.updated_at)
        .fetch_optional(&mut *tx)
        .await
        .ok()
        .flatten();
        let _ = tx.commit().await;
        row.map(Into::into).unwrap_or(def)
    }

    pub async fn list_by_tenant(&self, tenant_id: &str) -> Vec<McpServerDef> {
        let Ok(mut tx) = self.pool.begin().await else {
            return Vec::new();
        };
        if set_tenant_context(&mut tx, tenant_id).await.is_err() {
            return Vec::new();
        }
        let rows = sqlx::query_as::<_, McpServerRow>(
            "SELECT id, tenant_id, slug, label, description, url, auth_header, auth_scheme, \
                    credential_name, tool_allowlist, permissions, requires_approval, \
                    timeout_seconds, enabled, created_at, updated_at \
             FROM af_mcp_servers WHERE tenant_id = $1 ORDER BY slug",
        )
        .bind(tenant_id)
        .fetch_all(&mut *tx)
        .await
        .unwrap_or_default();
        let _ = tx.commit().await;
        rows.into_iter().map(Into::into).collect()
    }

    pub async fn get_by_slug(&self, tenant_id: &str, slug: &str) -> Option<McpServerDef> {
        let Ok(mut tx) = self.pool.begin().await else {
            return None;
        };
        if set_tenant_context(&mut tx, tenant_id).await.is_err() {
            return None;
        }
        let lowered = slug.trim().to_lowercase();
        let row = sqlx::query_as::<_, McpServerRow>(
            "SELECT id, tenant_id, slug, label, description, url, auth_header, auth_scheme, \
                    credential_name, tool_allowlist, permissions, requires_approval, \
                    timeout_seconds, enabled, created_at, updated_at \
             FROM af_mcp_servers WHERE tenant_id = $1 AND slug = $2",
        )
        .bind(tenant_id)
        .bind(lowered)
        .fetch_optional(&mut *tx)
        .await
        .ok()
        .flatten();
        let _ = tx.commit().await;
        row.map(Into::into)
    }

    pub async fn delete(&self, tenant_id: &str, id_or_slug: &str) -> bool {
        let Ok(mut tx) = self.pool.begin().await else {
            return false;
        };
        if set_tenant_context(&mut tx, tenant_id).await.is_err() {
            return false;
        }
        let lowered = id_or_slug.trim().to_lowercase();
        let deleted = sqlx::query(
            "DELETE FROM af_mcp_servers WHERE tenant_id = $1 AND (id = $2 OR slug = $3)",
        )
        .bind(tenant_id)
        .bind(id_or_slug)
        .bind(lowered)
        .execute(&mut *tx)
        .await
        .map(|r| r.rows_affected() > 0)
        .unwrap_or(false);
        let _ = tx.commit().await;
        deleted
    }
}

pub enum PlatformMcpServerStore {
    Memory(MemoryMcpServerStore),
    Postgres(PostgresMcpServerStore),
}

impl Default for PlatformMcpServerStore {
    fn default() -> Self {
        Self::Memory(MemoryMcpServerStore::default())
    }
}

impl PlatformMcpServerStore {
    pub fn memory() -> Self {
        Self::default()
    }

    pub fn postgres(s: PostgresMcpServerStore) -> Self {
        Self::Postgres(s)
    }

    pub async fn upsert(&self, def: McpServerDef) -> McpServerDef {
        match self {
            Self::Memory(s) => s.upsert(def).await,
            Self::Postgres(s) => s.upsert(def).await,
        }
    }

    pub async fn list_by_tenant(&self, tenant_id: &str) -> Vec<McpServerDef> {
        match self {
            Self::Memory(s) => s.list_by_tenant(tenant_id).await,
            Self::Postgres(s) => s.list_by_tenant(tenant_id).await,
        }
    }

    pub async fn get_by_slug(&self, tenant_id: &str, slug: &str) -> Option<McpServerDef> {
        match self {
            Self::Memory(s) => s.get_by_slug(tenant_id, slug).await,
            Self::Postgres(s) => s.get_by_slug(tenant_id, slug).await,
        }
    }

    pub async fn delete(&self, tenant_id: &str, id_or_slug: &str) -> bool {
        match self {
            Self::Memory(s) => s.delete(tenant_id, id_or_slug).await,
            Self::Postgres(s) => s.delete(tenant_id, id_or_slug).await,
        }
    }
}

/// Convert a registered `McpServerDef` into the transient `mcp_servers` JSON
/// object consumed by `services/ai-runtime/app/mcp/client.py`.
///
/// If `credential_name` is configured, emits a `{{credential.<name>}}` header
/// placeholder so the subsequent transient `resolve_graph_credentials` pass
/// injects the secret in memory without ever persisting plaintext credentials.
fn server_to_runtime_config(def: &McpServerDef) -> serde_json::Value {
    let mut entry = serde_json::Map::new();
    entry.insert("name".into(), serde_json::Value::String(def.slug.clone()));
    entry.insert("url".into(), serde_json::Value::String(def.url.clone()));
    entry.insert(
        "permissions".into(),
        serde_json::to_value(&def.permissions).unwrap_or_else(|_| serde_json::json!(["mcp:call"])),
    );
    entry.insert(
        "requires_approval".into(),
        serde_json::Value::Bool(def.requires_approval),
    );
    entry.insert(
        "timeout_seconds".into(),
        serde_json::json!(def.timeout_seconds),
    );
    if !def.tool_allowlist.is_empty() {
        entry.insert(
            "tool_allowlist".into(),
            serde_json::to_value(&def.tool_allowlist).unwrap_or_else(|_| serde_json::json!([])),
        );
    }
    if let Some(ref cred_name) = def.credential_name {
        let header_name = def
            .auth_header
            .as_deref()
            .filter(|h| !h.is_empty())
            .unwrap_or("Authorization");
        let header_val = match def.auth_scheme.as_deref().filter(|s| !s.is_empty()) {
            Some(scheme) => format!("{scheme} {{{{credential.{cred_name}}}}}"),
            None if header_name.eq_ignore_ascii_case("authorization") => {
                format!("Bearer {{{{credential.{cred_name}}}}}")
            }
            None => format!("{{{{credential.{cred_name}}}}}"),
        };
        let mut headers = serde_json::Map::new();
        headers.insert(
            header_name.to_string(),
            serde_json::Value::String(header_val),
        );
        entry.insert("headers".into(), serde_json::Value::Object(headers));
    }
    serde_json::Value::Object(entry)
}

/// Expand `mcp_server_refs` on every `Agent` node in a transient runtime graph
/// using the tenant's registered `McpServerDef`s.
///
/// - Skips disabled or unknown slugs without leaking cross-tenant servers.
/// - Appends resolved entries to `mcp_servers` (preserving existing inline
///   server entries without name collisions).
/// - Adds each registered server's hostname to `mcp_allow_hosts` (deduplicated)
///   so AI Runtime's host allowlist permits the approved endpoint while keeping
///   private/loopback/metadata SSRF blocking and DNS IP pinning intact.
pub async fn expand_mcp_server_refs_in_graph(
    mut graph: workflow_core::WorkflowGraph,
    store: &PlatformMcpServerStore,
    tenant_id: &str,
) -> workflow_core::WorkflowGraph {
    for node in &mut graph.nodes {
        if node.node_type != workflow_core::NodeType::Agent {
            continue;
        }
        let Some(cfg) = node.config.as_mut().and_then(|v| v.as_object_mut()) else {
            continue;
        };
        let refs: Vec<String> = match cfg.remove("mcp_server_refs") {
            Some(serde_json::Value::Array(items)) => items
                .into_iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_lowercase()))
                .filter(|s| !s.is_empty())
                .collect(),
            _ => continue,
        };
        if refs.is_empty() {
            continue;
        }

        let mut servers = match cfg.get("mcp_servers").and_then(|v| v.as_array()) {
            Some(existing) => existing.clone(),
            None => Vec::new(),
        };
        let mut seen_names: HashSet<String> = servers
            .iter()
            .filter_map(|v| v.get("name").and_then(|n| n.as_str()))
            .map(|s| s.trim().to_lowercase())
            .collect();

        let mut allow_hosts: Vec<String> = cfg
            .get("mcp_allow_hosts")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.trim().to_lowercase()))
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let mut seen_hosts: HashSet<String> = allow_hosts.iter().cloned().collect();

        for slug in refs {
            if seen_names.contains(&slug) {
                continue;
            }
            let Some(def) = store.get_by_slug(tenant_id, &slug).await else {
                continue;
            };
            if !def.enabled {
                continue;
            }
            if let Ok(parsed) = reqwest::Url::parse(&def.url) {
                if let Some(host) = parsed.host_str() {
                    let lowered = host.to_lowercase();
                    if seen_hosts.insert(lowered.clone()) {
                        allow_hosts.push(lowered);
                    }
                }
            }
            seen_names.insert(def.slug.clone());
            servers.push(server_to_runtime_config(&def));
        }

        if !servers.is_empty() {
            cfg.insert("mcp_servers".into(), serde_json::Value::Array(servers));
        }
        if !allow_hosts.is_empty() {
            cfg.insert(
                "mcp_allow_hosts".into(),
                serde_json::Value::Array(
                    allow_hosts
                        .into_iter()
                        .map(serde_json::Value::String)
                        .collect(),
                ),
            );
        }
    }
    graph
}

#[cfg(test)]
mod tests {
    use super::*;
    use workflow_core::{Node, NodeType, WorkflowGraph};

    fn sample_input(slug: &str) -> UpsertMcpServerInput {
        UpsertMcpServerInput {
            slug: slug.into(),
            label: "CRM MCP".into(),
            description: "Customer records".into(),
            url: "https://mcp.crm.example.com/rpc".into(),
            auth_header: Some("Authorization".into()),
            auth_scheme: Some("Bearer".into()),
            credential_name: Some("crm_mcp_token".into()),
            tool_allowlist: vec!["lookup_account".into()],
            permissions: Some(vec!["mcp:call".into(), "crm:read".into()]),
            requires_approval: true,
            timeout_seconds: Some(15.0),
            enabled: true,
        }
    }

    #[test]
    fn validation_rejects_bad_slug_embedded_creds_and_invalid_headers() {
        assert!(validate_and_build("t1", sample_input("bad slug!")).is_err());

        let mut with_userinfo = sample_input("crm");
        with_userinfo.url = "https://user:secret@mcp.example.com/rpc".into();
        assert!(validate_and_build("t1", with_userinfo).is_err());

        let mut bad_scheme = sample_input("crm");
        bad_scheme.url = "ftp://mcp.example.com/rpc".into();
        assert!(validate_and_build("t1", bad_scheme).is_err());

        let mut bad_header = sample_input("crm");
        bad_header.auth_header = Some("Bad Header\r\n".into());
        assert!(validate_and_build("t1", bad_header).is_err());

        let mut bad_cred = sample_input("crm");
        bad_cred.credential_name = Some("{{injected}}".into());
        assert!(validate_and_build("t1", bad_cred).is_err());
    }

    #[tokio::test]
    async fn expand_mcp_server_refs_injects_template_header_and_allow_hosts_isolated_by_tenant() {
        let store = PlatformMcpServerStore::memory();
        let def_t1 = validate_and_build("tenant-1", sample_input("crm")).unwrap();
        store.upsert(def_t1).await;

        let mut disabled = sample_input("disabled-srv");
        disabled.enabled = false;
        store
            .upsert(validate_and_build("tenant-1", disabled).unwrap())
            .await;

        let def_t2 = validate_and_build("tenant-2", sample_input("other-tenant-srv")).unwrap();
        store.upsert(def_t2).await;

        let graph = WorkflowGraph {
            workflow_version_id: "v1".into(),
            nodes: vec![Node {
                id: "agent1".into(),
                node_type: NodeType::Agent,
                config: Some(serde_json::json!({
                    "prompt_template": "hello",
                    "mcp_server_refs": ["crm", "disabled-srv", "other-tenant-srv"]
                })),
            }],
            edges: vec![],
            input_schema: vec![],
            output_schema: vec![],
        };

        let expanded = expand_mcp_server_refs_in_graph(graph, &store, "tenant-1").await;
        let cfg = expanded.nodes[0].config.as_ref().unwrap();
        assert!(cfg.get("mcp_server_refs").is_none());

        let servers = cfg["mcp_servers"].as_array().unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0]["name"], "crm");
        assert_eq!(servers[0]["url"], "https://mcp.crm.example.com/rpc");
        assert_eq!(
            servers[0]["headers"]["Authorization"],
            "Bearer {{credential.crm_mcp_token}}"
        );
        assert_eq!(servers[0]["requires_approval"], true);
        assert_eq!(
            servers[0]["tool_allowlist"],
            serde_json::json!(["lookup_account"])
        );

        let allow_hosts = cfg["mcp_allow_hosts"].as_array().unwrap();
        assert_eq!(allow_hosts, &vec![serde_json::json!("mcp.crm.example.com")]);
    }
}
