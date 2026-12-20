// Copyright © 2026 北京祺智科技有限公司. All rights reserved.
// https://www.qzso.com/ · managecode@gmail.com

//! Control-plane proxy routes for tenant-isolated Skill / Capability versions
//! managed by Trigix AI Runtime (`/v1/skills/*`).
//!
//! Security boundary:
//! - Every route derives `tenant_id` exclusively from authenticated `Claims`
//!   (ignoring any caller-supplied `tenant_id` in query or JSON body).
//! - Mutating operations enforce `require_write` RBAC and emit `AuditEvent`s.
//! - Outbound requests to AI Runtime carry `AI_RUNTIME_AUTH_TOKEN` when configured.

use super::*;

#[derive(Deserialize)]
struct ListSkillsQuery {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    include_deprecated: Option<bool>,
}

#[derive(Deserialize)]
struct GetSkillQuery {
    #[serde(default)]
    version: Option<String>,
}

async fn skills_list_handler(
    State(_state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Query(q): Query<ListSkillsQuery>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let tenant = effective_tenant_id(&claims, "tenant-1");
    let base = ai_runtime_base()?;
    let url = format!("{base}/v1/skills");
    let mut query: Vec<(&str, String)> = vec![("tenant_id", tenant)];
    if let Some(name) = q.name.filter(|s| !s.trim().is_empty()) {
        query.push(("name", name));
    }
    if let Some(include_deprecated) = q.include_deprecated {
        query.push(("include_deprecated", include_deprecated.to_string()));
    }
    ai_runtime_forward_json(reqwest::Client::new().get(&url).query(&query)).await
}

async fn skills_register_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Json(mut payload): Json<serde_json::Value>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_write(&claims)?;
    let tenant = effective_tenant_id(&claims, "tenant-1");
    let obj = payload.as_object_mut().ok_or_else(|| ApiError {
        status: StatusCode::BAD_REQUEST,
        message: "Skill payload must be a JSON object".to_string(),
    })?;
    // Always bind tenant_id to the authenticated host tenant.
    obj.insert(
        "tenant_id".to_string(),
        serde_json::Value::String(tenant.clone()),
    );
    let skill_name = obj
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let skill_version = obj
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let base = ai_runtime_base()?;
    let url = format!("{base}/v1/skills");
    let (status, body) =
        ai_runtime_forward_json(reqwest::Client::new().post(&url).json(&payload)).await?;
    state.audit_store.record(
        &tenant,
        audit_action::SKILL_REGISTERED,
        "skill",
        &format!("{skill_name}@{skill_version}"),
        Some(serde_json::json!({
            "name": skill_name,
            "version": skill_version,
        })),
    );
    Ok((status, body))
}

async fn skills_get_handler(
    State(_state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(name): Path<String>,
    Query(q): Query<GetSkillQuery>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let tenant = effective_tenant_id(&claims, "tenant-1");
    let base = ai_runtime_base()?;
    let url = format!("{base}/v1/skills/{}", urlencode(&name));
    let mut query: Vec<(&str, String)> = vec![("tenant_id", tenant)];
    if let Some(version) = q.version.filter(|s| !s.trim().is_empty()) {
        query.push(("version", version));
    }
    ai_runtime_forward_json(reqwest::Client::new().get(&url).query(&query)).await
}

async fn skills_activate_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path((name, version)): Path<(String, String)>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_write(&claims)?;
    let tenant = effective_tenant_id(&claims, "tenant-1");
    let base = ai_runtime_base()?;
    let url = format!(
        "{base}/v1/skills/{}/versions/{}/activate",
        urlencode(&name),
        urlencode(&version)
    );
    let (status, body) = ai_runtime_forward_json(
        reqwest::Client::new()
            .post(&url)
            .query(&[("tenant_id", tenant.as_str())]),
    )
    .await?;
    state.audit_store.record(
        &tenant,
        audit_action::SKILL_ACTIVATED,
        "skill",
        &format!("{name}@{version}"),
        Some(serde_json::json!({ "name": name, "version": version })),
    );
    Ok((status, body))
}

async fn skills_deprecate_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path((name, version)): Path<(String, String)>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_write(&claims)?;
    let tenant = effective_tenant_id(&claims, "tenant-1");
    let base = ai_runtime_base()?;
    let url = format!(
        "{base}/v1/skills/{}/versions/{}/deprecate",
        urlencode(&name),
        urlencode(&version)
    );
    let (status, body) = ai_runtime_forward_json(
        reqwest::Client::new()
            .post(&url)
            .query(&[("tenant_id", tenant.as_str())]),
    )
    .await?;
    state.audit_store.record(
        &tenant,
        audit_action::SKILL_DEPRECATED,
        "skill",
        &format!("{name}@{version}"),
        Some(serde_json::json!({ "name": name, "version": version })),
    );
    Ok((status, body))
}

async fn skills_delete_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path((name, version)): Path<(String, String)>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    require_write(&claims)?;
    let tenant = effective_tenant_id(&claims, "tenant-1");
    let base = ai_runtime_base()?;
    let url = format!(
        "{base}/v1/skills/{}/versions/{}",
        urlencode(&name),
        urlencode(&version)
    );
    let (status, body) = ai_runtime_forward_json(
        reqwest::Client::new()
            .delete(&url)
            .query(&[("tenant_id", tenant.as_str())]),
    )
    .await?;
    state.audit_store.record(
        &tenant,
        audit_action::SKILL_DELETED,
        "skill",
        &format!("{name}@{version}"),
        Some(serde_json::json!({ "name": name, "version": version })),
    );
    Ok((status, body))
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/skills",
            get(skills_list_handler).post(skills_register_handler),
        )
        .route("/v1/skills/:name", get(skills_get_handler))
        .route(
            "/v1/skills/:name/versions/:version/activate",
            post(skills_activate_handler),
        )
        .route(
            "/v1/skills/:name/versions/:version/deprecate",
            post(skills_deprecate_handler),
        )
        .route(
            "/v1/skills/:name/versions/:version",
            delete(skills_delete_handler),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::{HeaderMap, Request};
    use std::sync::{Arc, Mutex};
    use tower::ServiceExt;

    static AI_PROXY_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn skills_and_memory_proxies_enforce_tenant_rbac_auth_and_audit() {
        let _env_guard = AI_PROXY_ENV_LOCK.lock().await;

        type CapturedRecord = (
            String,
            Option<String>,
            Option<String>,
            Option<serde_json::Value>,
        );

        #[derive(Clone)]
        struct Capture {
            records: Arc<Mutex<Vec<CapturedRecord>>>,
        }

        let cap = Capture {
            records: Arc::new(Mutex::new(Vec::new())),
        };

        let mock_ai = Router::new()
            .route(
                "/v1/skills",
                get(
                    |State(c): State<Capture>,
                     headers: HeaderMap,
                     Query(q): Query<HashMap<String, String>>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        c.records.lock().unwrap().push((
                            "GET /v1/skills".into(),
                            auth,
                            q.get("tenant_id").cloned(),
                            None,
                        ));
                        Json(serde_json::json!([]))
                    },
                )
                .post(
                    |State(c): State<Capture>,
                     headers: HeaderMap,
                     Json(body): Json<serde_json::Value>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        let tid = body
                            .get("tenant_id")
                            .and_then(|v| v.as_str())
                            .map(str::to_owned);
                        c.records.lock().unwrap().push((
                            "POST /v1/skills".into(),
                            auth,
                            tid,
                            Some(body.clone()),
                        ));
                        (StatusCode::CREATED, Json(body))
                    },
                ),
            )
            .route(
                "/v1/skills/:name/versions/:version/activate",
                post(
                    |State(c): State<Capture>,
                     headers: HeaderMap,
                     Query(q): Query<HashMap<String, String>>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        c.records.lock().unwrap().push((
                            "POST activate".into(),
                            auth,
                            q.get("tenant_id").cloned(),
                            None,
                        ));
                        Json(serde_json::json!({ "is_active": true }))
                    },
                ),
            )
            .route(
                "/v1/memory/long-term",
                post(
                    |State(c): State<Capture>,
                     headers: HeaderMap,
                     Json(body): Json<serde_json::Value>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        let tid = body
                            .get("tenant_id")
                            .and_then(|v| v.as_str())
                            .map(str::to_owned);
                        c.records.lock().unwrap().push((
                            "POST /v1/memory/long-term".into(),
                            auth,
                            tid,
                            Some(body),
                        ));
                        Json(serde_json::json!({ "id": "mem-1", "content": "saved" }))
                    },
                ),
            )
            .route(
                "/v1/memory/long-term/search",
                post(
                    |State(c): State<Capture>,
                     headers: HeaderMap,
                     Json(body): Json<serde_json::Value>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        let tid = body
                            .get("tenant_id")
                            .and_then(|v| v.as_str())
                            .map(str::to_owned);
                        c.records.lock().unwrap().push((
                            "POST /v1/memory/long-term/search".into(),
                            auth,
                            tid,
                            Some(body),
                        ));
                        Json(serde_json::json!([]))
                    },
                ),
            )
            .route(
                "/v1/memory/sessions/:session_id",
                delete(
                    |State(c): State<Capture>,
                     headers: HeaderMap,
                     Query(q): Query<HashMap<String, String>>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        c.records.lock().unwrap().push((
                            "DELETE /v1/memory/sessions".into(),
                            auth,
                            q.get("tenant_id").cloned(),
                            None,
                        ));
                        Json(serde_json::json!({ "ok": true, "deleted": 1 }))
                    },
                ),
            )
            .with_state(cap.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_ai).await;
        });

        let prev_base = std::env::var("AI_RUNTIME_BASE_URL").ok();
        let prev_token = std::env::var("AI_RUNTIME_AUTH_TOKEN").ok();
        let shared_token = "platform-proxy-secret-token-0123456789abcdef";
        std::env::set_var("AI_RUNTIME_BASE_URL", format!("http://{addr}"));
        std::env::set_var("AI_RUNTIME_AUTH_TOKEN", shared_token);

        let app = router();
        let exp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        let admin_claims = Claims {
            sub: "u-admin".into(),
            tenant_id: "tenant-alpha".into(),
            workspace_id: "ws-1".into(),
            project_id: "proj-1".into(),
            exp,
            role: crate::auth::Role::Admin,
            user_id: Some("u-admin".into()),
            email: None,
        };
        let viewer_claims = Claims {
            sub: "u-viewer".into(),
            tenant_id: "tenant-alpha".into(),
            workspace_id: "ws-1".into(),
            project_id: "proj-1".into(),
            exp,
            role: crate::auth::Role::Viewer,
            user_id: Some("u-viewer".into()),
            email: None,
        };
        let admin_jwt = sign_token(&admin_claims).unwrap();
        let viewer_jwt = sign_token(&viewer_claims).unwrap();

        // 1) Verify RBAC guard behavior when auth enforcement is enabled (without mutating
        // process-wide AUTH_REQUIRED so sibling parallel tests are never affected).
        assert_eq!(
            require_write_inner(&Some(viewer_claims.clone()), true)
                .unwrap_err()
                .status,
            StatusCode::FORBIDDEN
        );
        assert!(require_write_inner(&Some(admin_claims.clone()), true).is_ok());

        // Viewer read/search routes work and enforce JWT tenant_id over spoofed inputs.
        let viewer_list = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/skills?tenant_id=spoofed-query")
                    .header("authorization", format!("Bearer {viewer_jwt}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(viewer_list.status(), StatusCode::OK);

        let viewer_search = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/memory/long-term/search")
                    .header("authorization", format!("Bearer {viewer_jwt}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({ "tenant_id": "spoofed", "query": "pref" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(viewer_search.status(), StatusCode::OK);

        // 2) Admin registers skill (spoofed tenant_id must be overwritten, status 201 preserved).
        let reg_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/skills")
                    .header("authorization", format!("Bearer {admin_jwt}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "tenant_id": "spoofed-tenant",
                            "name": "triage",
                            "version": "1.0.0",
                            "description": "triage",
                            "instructions": "steps"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reg_resp.status(), StatusCode::CREATED);

        let act_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/skills/triage/versions/1.0.0/activate")
                    .header("authorization", format!("Bearer {admin_jwt}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(act_resp.status(), StatusCode::OK);

        // 3) Admin writes long-term memory and clears session memory.
        let mem_put = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/memory/long-term")
                    .header("authorization", format!("Bearer {admin_jwt}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "tenant_id": "spoofed-tenant",
                            "namespace": "prefs",
                            "content": "prefers concise Chinese"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(mem_put.status(), StatusCode::OK);

        let sess_del = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/v1/memory/sessions/sess-42")
                    .header("authorization", format!("Bearer {admin_jwt}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sess_del.status(), StatusCode::OK);

        // 4) Audit Log recorded all mutating operations under tenant-alpha.
        let audit_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/audit-log?tenant_id=tenant-alpha&limit=20")
                    .header("authorization", format!("Bearer {admin_jwt}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(audit_resp.status(), StatusCode::OK);
        let audit_bytes = to_bytes(audit_resp.into_body(), usize::MAX).await.unwrap();
        let audit_text = String::from_utf8(audit_bytes.to_vec()).unwrap();
        assert!(audit_text.contains(audit_action::SKILL_REGISTERED));
        assert!(audit_text.contains(audit_action::SKILL_ACTIVATED));
        assert!(audit_text.contains(audit_action::MEMORY_LONG_TERM_WRITTEN));
        assert!(audit_text.contains(audit_action::MEMORY_SESSION_CLEARED));

        // Restore env & stop mock server.
        match prev_base {
            Some(v) => std::env::set_var("AI_RUNTIME_BASE_URL", v),
            None => std::env::remove_var("AI_RUNTIME_BASE_URL"),
        }
        match prev_token {
            Some(v) => std::env::set_var("AI_RUNTIME_AUTH_TOKEN", v),
            None => std::env::remove_var("AI_RUNTIME_AUTH_TOKEN"),
        }
        server.abort();

        // Verify every upstream call carried Bearer AI_RUNTIME_AUTH_TOKEN and tenant-alpha.
        let records = cap.records.lock().unwrap();
        assert_eq!(records.len(), 6);
        let expected_auth = format!("Bearer {shared_token}");
        for (op, auth, tid, _) in records.iter() {
            assert_eq!(
                auth.as_deref(),
                Some(expected_auth.as_str()),
                "{op} missing forwarded AI_RUNTIME_AUTH_TOKEN"
            );
            assert_eq!(
                tid.as_deref(),
                Some("tenant-alpha"),
                "{op} did not enforce host JWT tenant_id"
            );
        }
    }
}
