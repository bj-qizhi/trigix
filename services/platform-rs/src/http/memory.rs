// Copyright © 2026 北京祺智科技有限公司. All rights reserved.
// https://www.qzso.com/ · managecode@gmail.com

//! Control-plane proxy routes for tenant-isolated Session Memory and
//! Long-Term Memory managed by Trigix AI Runtime (`/v1/memory/*`).
//!
//! Security boundary:
//! - Every route derives `tenant_id` exclusively from authenticated `Claims`
//!   (ignoring any caller-supplied `tenant_id` in query or JSON body).
//! - Mutating operations enforce `require_write` RBAC and emit `AuditEvent`s.
//! - Outbound requests to AI Runtime carry `AI_RUNTIME_AUTH_TOKEN` when configured.

use super::*;

#[derive(Deserialize)]
struct SessionMemoryQuery {
    #[serde(default)]
    limit: Option<u32>,
}

async fn memory_get_session_handler(
    State(_state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(session_id): Path<String>,
    Query(q): Query<SessionMemoryQuery>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let tenant = effective_tenant_id(&claims, "tenant-1");
    let base = ai_runtime_base()?;
    let url = format!("{base}/v1/memory/sessions/{}", urlencode(&session_id));
    let mut query: Vec<(&str, String)> = vec![("tenant_id", tenant)];
    if let Some(limit) = q.limit {
        query.push(("limit", limit.to_string()));
    }
    ai_runtime_forward_json(reqwest::Client::new().get(&url).query(&query)).await
}

async fn memory_append_session_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(session_id): Path<String>,
    Json(mut payload): Json<serde_json::Value>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_write(&claims)?;
    let tenant = effective_tenant_id(&claims, "tenant-1");
    let obj = payload.as_object_mut().ok_or_else(|| ApiError {
        status: StatusCode::BAD_REQUEST,
        message: "Memory payload must be a JSON object".to_string(),
    })?;
    obj.insert(
        "tenant_id".to_string(),
        serde_json::Value::String(tenant.clone()),
    );
    let message_count = obj
        .get("messages")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);

    let base = ai_runtime_base()?;
    let url = format!(
        "{base}/v1/memory/sessions/{}/messages",
        urlencode(&session_id)
    );
    let (status, body) =
        ai_runtime_forward_json(reqwest::Client::new().post(&url).json(&payload)).await?;
    state.audit_store.record(
        &tenant,
        audit_action::MEMORY_SESSION_APPENDED,
        "memory_session",
        &session_id,
        Some(serde_json::json!({ "message_count": message_count })),
    );
    Ok((status, body))
}

async fn memory_clear_session_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(session_id): Path<String>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_write(&claims)?;
    let tenant = effective_tenant_id(&claims, "tenant-1");
    let base = ai_runtime_base()?;
    let url = format!("{base}/v1/memory/sessions/{}", urlencode(&session_id));
    let (status, body) = ai_runtime_forward_json(
        reqwest::Client::new()
            .delete(&url)
            .query(&[("tenant_id", tenant.as_str())]),
    )
    .await?;
    state.audit_store.record(
        &tenant,
        audit_action::MEMORY_SESSION_CLEARED,
        "memory_session",
        &session_id,
        None,
    );
    Ok((status, body))
}

async fn memory_put_long_term_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Json(mut payload): Json<serde_json::Value>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_write(&claims)?;
    let tenant = effective_tenant_id(&claims, "tenant-1");
    let obj = payload.as_object_mut().ok_or_else(|| ApiError {
        status: StatusCode::BAD_REQUEST,
        message: "Memory payload must be a JSON object".to_string(),
    })?;
    obj.insert(
        "tenant_id".to_string(),
        serde_json::Value::String(tenant.clone()),
    );
    let namespace = obj
        .get("namespace")
        .and_then(|v| v.as_str())
        .unwrap_or("default")
        .to_string();

    let base = ai_runtime_base()?;
    let url = format!("{base}/v1/memory/long-term");
    let (status, body) =
        ai_runtime_forward_json(reqwest::Client::new().post(&url).json(&payload)).await?;
    let memory_id = body
        .0
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    state.audit_store.record(
        &tenant,
        audit_action::MEMORY_LONG_TERM_WRITTEN,
        "memory_long_term",
        &memory_id,
        Some(serde_json::json!({ "namespace": namespace })),
    );
    Ok((status, body))
}

async fn memory_search_long_term_handler(
    State(_state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Json(mut payload): Json<serde_json::Value>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let tenant = effective_tenant_id(&claims, "tenant-1");
    let obj = payload.as_object_mut().ok_or_else(|| ApiError {
        status: StatusCode::BAD_REQUEST,
        message: "Memory search payload must be a JSON object".to_string(),
    })?;
    obj.insert("tenant_id".to_string(), serde_json::Value::String(tenant));

    let base = ai_runtime_base()?;
    let url = format!("{base}/v1/memory/long-term/search");
    ai_runtime_forward_json(reqwest::Client::new().post(&url).json(&payload)).await
}

async fn memory_delete_long_term_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(memory_id): Path<String>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_write(&claims)?;
    let tenant = effective_tenant_id(&claims, "tenant-1");
    let base = ai_runtime_base()?;
    let url = format!("{base}/v1/memory/long-term/{}", urlencode(&memory_id));
    let (status, body) = ai_runtime_forward_json(
        reqwest::Client::new()
            .delete(&url)
            .query(&[("tenant_id", tenant.as_str())]),
    )
    .await?;
    state.audit_store.record(
        &tenant,
        audit_action::MEMORY_LONG_TERM_DELETED,
        "memory_long_term",
        &memory_id,
        None,
    );
    Ok((status, body))
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/memory/sessions/:session_id",
            get(memory_get_session_handler).delete(memory_clear_session_handler),
        )
        .route(
            "/v1/memory/sessions/:session_id/messages",
            post(memory_append_session_handler),
        )
        .route("/v1/memory/long-term", post(memory_put_long_term_handler))
        .route(
            "/v1/memory/long-term/search",
            post(memory_search_long_term_handler),
        )
        .route(
            "/v1/memory/long-term/:memory_id",
            delete(memory_delete_long_term_handler),
        )
}
