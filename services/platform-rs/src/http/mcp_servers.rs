// Copyright © 2026 北京祺智科技有限公司. All rights reserved.
// https://www.qzso.com/ · managecode@gmail.com

//! Control-plane CRUD API for the tenant-scoped MCP Server Registry
//! (`/v1/mcp-servers`).
//!
//! Security posture:
//! - Every route derives `tenant_id` exclusively from authenticated `Claims`.
//! - Plaintext secrets are never accepted or stored here; authentication binds
//!   to a named tenant `Credential` (`credential_name`) resolved transiently
//!   inside `prepare_runtime_graph`.
//! - Mutating routes require write permission (`require_write`) and emit
//!   `AuditEvent` records.

use super::*;
use crate::mcp_servers::{validate_and_build, McpServerDef, UpsertMcpServerInput};

async fn mcp_servers_list_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
) -> Result<Json<Vec<McpServerDef>>, ApiError> {
    let tenant_id = effective_tenant_id(&claims, "tenant-1");
    Ok(Json(
        state.mcp_server_store.list_by_tenant(&tenant_id).await,
    ))
}

async fn mcp_servers_get_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(slug): Path<String>,
) -> Result<Json<McpServerDef>, ApiError> {
    let tenant_id = effective_tenant_id(&claims, "tenant-1");
    state
        .mcp_server_store
        .get_by_slug(&tenant_id, &slug)
        .await
        .map(Json)
        .ok_or_else(|| ApiError {
            status: StatusCode::NOT_FOUND,
            message: "MCP server not found".to_string(),
        })
}

async fn mcp_servers_upsert_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Json(body): Json<UpsertMcpServerInput>,
) -> Result<(StatusCode, Json<McpServerDef>), ApiError> {
    require_write(&claims)?;
    let tenant_id = effective_tenant_id(&claims, "tenant-1");
    let def = validate_and_build(&tenant_id, body).map_err(|msg| ApiError {
        status: StatusCode::BAD_REQUEST,
        message: msg,
    })?;
    let saved = state.mcp_server_store.upsert(def).await;
    state.audit_store.record(
        &tenant_id,
        audit_action::MCP_SERVER_UPSERTED,
        "mcp_server",
        &saved.slug,
        Some(serde_json::json!({
            "id": saved.id,
            "slug": saved.slug,
            "url": saved.url,
            "credential_name": saved.credential_name,
            "requires_approval": saved.requires_approval,
            "enabled": saved.enabled,
        })),
    );
    Ok((StatusCode::CREATED, Json(saved)))
}

async fn mcp_servers_delete_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(id_or_slug): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_write(&claims)?;
    let tenant_id = effective_tenant_id(&claims, "tenant-1");
    if state.mcp_server_store.delete(&tenant_id, &id_or_slug).await {
        state.audit_store.record(
            &tenant_id,
            audit_action::MCP_SERVER_DELETED,
            "mcp_server",
            &id_or_slug,
            None,
        );
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError {
            status: StatusCode::NOT_FOUND,
            message: "MCP server not found".to_string(),
        })
    }
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/mcp-servers",
            get(mcp_servers_list_handler).post(mcp_servers_upsert_handler),
        )
        .route(
            "/v1/mcp-servers/:id_or_slug",
            get(mcp_servers_get_handler).delete(mcp_servers_delete_handler),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use tower::ServiceExt;
    use workflow_core::{Node, NodeType, WorkflowGraph};

    fn jwt_for(tenant_id: &str, role: crate::auth::Role) -> String {
        let exp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        sign_token(&Claims {
            sub: format!("user-{tenant_id}"),
            tenant_id: tenant_id.into(),
            workspace_id: "ws-1".into(),
            project_id: "proj-1".into(),
            exp,
            role,
            user_id: Some(format!("user-{tenant_id}")),
            email: None,
        })
        .unwrap()
    }

    #[tokio::test]
    async fn mcp_server_registry_crud_tenant_isolation_and_audit() {
        let app = router();
        let t1_jwt = jwt_for("tenant-alpha", crate::auth::Role::Admin);
        let t2_jwt = jwt_for("tenant-beta", crate::auth::Role::Admin);

        // Register an MCP server under tenant-alpha (referencing credential by name only).
        let create_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/mcp-servers")
                    .header("authorization", format!("Bearer {t1_jwt}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "slug": "github-mcp",
                            "label": "GitHub MCP",
                            "description": "Issue & PR search",
                            "url": "https://mcp.github.example.com/rpc",
                            "auth_header": "Authorization",
                            "auth_scheme": "Bearer",
                            "credential_name": "gh_mcp_pat",
                            "tool_allowlist": ["list_issues"],
                            "permissions": ["mcp:call", "repo:read"],
                            "requires_approval": false
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_resp.status(), StatusCode::CREATED);

        // Embedded userinfo credentials in URL must be rejected.
        let bad_url_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/mcp-servers")
                    .header("authorization", format!("Bearer {t1_jwt}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "slug": "leaky",
                            "label": "Leaky",
                            "url": "https://user:plaintext@mcp.example.com/rpc"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_url_resp.status(), StatusCode::BAD_REQUEST);

        // Tenant-beta cannot see or delete tenant-alpha's server.
        let t2_list = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/mcp-servers")
                    .header("authorization", format!("Bearer {t2_jwt}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let t2_body: serde_json::Value =
            serde_json::from_slice(&to_bytes(t2_list.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(t2_body.as_array().unwrap().len(), 0);

        let t2_del = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/v1/mcp-servers/github-mcp")
                    .header("authorization", format!("Bearer {t2_jwt}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(t2_del.status(), StatusCode::NOT_FOUND);

        // Tenant-alpha can get by slug and delete cleanly.
        let t1_get = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/mcp-servers/github-mcp")
                    .header("authorization", format!("Bearer {t1_jwt}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(t1_get.status(), StatusCode::OK);

        let t1_del = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/v1/mcp-servers/github-mcp")
                    .header("authorization", format!("Bearer {t1_jwt}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(t1_del.status(), StatusCode::NO_CONTENT);

        // Audit Log records both upsert and delete.
        let audit_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/audit-log?tenant_id=tenant-alpha&limit=20")
                    .header("authorization", format!("Bearer {t1_jwt}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(audit_resp.status(), StatusCode::OK);
        let audit_text = String::from_utf8(
            to_bytes(audit_resp.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(audit_text.contains(audit_action::MCP_SERVER_UPSERTED));
        assert!(audit_text.contains(audit_action::MCP_SERVER_DELETED));
    }

    #[tokio::test]
    async fn prepare_runtime_graph_expands_mcp_refs_and_resolves_credentials_transiently() {
        let state = default_app_state();

        // Store a tenant Credential and a managed MCP server referencing it.
        state
            .credential_store
            .create(
                "tenant-alpha",
                "crm_secret_key",
                "super-secret-crm-token-999",
            )
            .await
            .unwrap();
        let def = validate_and_build(
            "tenant-alpha",
            UpsertMcpServerInput {
                slug: "crm-mcp".into(),
                label: "CRM MCP".into(),
                description: "CRM tools".into(),
                url: "https://mcp.crm.example.com/rpc".into(),
                auth_header: Some("Authorization".into()),
                auth_scheme: Some("Bearer".into()),
                credential_name: Some("crm_secret_key".into()),
                tool_allowlist: vec!["get_lead".into()],
                permissions: Some(vec!["mcp:call".into()]),
                requires_approval: true,
                timeout_seconds: Some(25.0),
                enabled: true,
            },
        )
        .unwrap();
        state.mcp_server_store.upsert(def).await;

        let persisted_graph = WorkflowGraph {
            workflow_version_id: "v-mcp-1".into(),
            nodes: vec![Node {
                id: "agent1".into(),
                node_type: NodeType::Agent,
                config: Some(serde_json::json!({
                    "prompt_template": "Look up lead {{input.id}}",
                    "mcp_server_refs": ["crm-mcp"]
                })),
            }],
            edges: vec![],
            input_schema: vec![],
            output_schema: vec![],
        };

        let runtime_graph =
            prepare_runtime_graph(&persisted_graph, &state, "tenant-alpha", "default").await;

        // Runtime graph carries resolved secret header and allowlisted host.
        let rt_cfg = runtime_graph.nodes[0].config.as_ref().unwrap();
        assert!(rt_cfg.get("mcp_server_refs").is_none());
        assert_eq!(
            rt_cfg["mcp_servers"][0]["headers"]["Authorization"],
            "Bearer super-secret-crm-token-999"
        );
        assert_eq!(
            rt_cfg["mcp_allow_hosts"],
            serde_json::json!(["mcp.crm.example.com"])
        );
        assert_eq!(rt_cfg["mcp_servers"][0]["requires_approval"], true);

        // Original persisted graph remains completely free of secrets.
        let persisted_json = serde_json::to_string(&persisted_graph).unwrap();
        assert!(!persisted_json.contains("super-secret-crm-token-999"));
        assert!(persisted_json.contains("crm-mcp"));
    }
}
