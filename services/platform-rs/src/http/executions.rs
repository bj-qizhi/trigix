// Copyright © 2026 北京祺智科技有限公司. All rights reserved.
// https://www.qzso.com/ · managecode@gmail.com

use super::*;

async fn start_execution(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Json(mut request): Json<StartExecutionRequest>,
) -> Result<(StatusCode, Json<ExecutionRecord>), ApiError> {
    if DRAINING.load(Ordering::Relaxed) {
        return Err(ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: "Server is shutting down; new executions are not accepted.".to_string(),
        });
    }
    request.tenant_id = effective_tenant_id(&claims, &request.tenant_id);
    state
        .billing_store
        .check_execution_quota(&request.tenant_id)
        .map_err(|e| ApiError {
            status: StatusCode::PAYMENT_REQUIRED,
            message: e,
        })?;
    request.graph = strip_injected_sub_graphs(request.graph);
    request.runtime_graph =
        Some(prepare_runtime_graph(&request.graph, &state, &request.tenant_id, DEFAULT_SET).await);
    let running = state
        .execution_service
        .count_all_running()
        .await
        .unwrap_or(0);
    if running >= max_concurrent_executions() {
        return Err(ApiError::bad_request(&format!(
            "Too many concurrent executions ({running}/{max}). Try again shortly.",
            max = max_concurrent_executions()
        )));
    }
    let tenant_running = state
        .execution_service
        .count_running_by_tenant(&request.tenant_id)
        .await
        .unwrap_or(0);
    let per_tenant_max = max_executions_per_tenant();
    if tenant_running >= per_tenant_max {
        return Err(ApiError::bad_request(&format!(
            "Tenant execution limit reached ({tenant_running}/{per_tenant_max} active). Try again when a run completes."
        )));
    }
    let prev_used = state
        .billing_store
        .billing_status(&request.tenant_id)
        .usage
        .executions_used;
    let record = state.execution_service.start(request).await?;
    info!(execution_id = %record.id, tenant_id = %record.tenant_id, "execution started");
    METRIC_EXEC_STARTED.fetch_add(1, Ordering::Relaxed);
    METRIC_EXEC_RUNNING.fetch_add(1, Ordering::Relaxed);
    state.billing_store.increment_execution(&record.tenant_id);
    spawn_quota_alert(&state, &record.tenant_id, prev_used);
    state.audit_store.record(
        &record.tenant_id,
        audit_action::EXECUTION_STARTED,
        "execution",
        &record.id,
        None,
    );
    fire_event(
        Arc::clone(&state.subscription_store),
        record.tenant_id.clone(),
        EVENT_EXECUTION_STARTED,
        serde_json::json!({"execution_id": &record.id, "workflow_id": &record.workflow_id, "status": "running"}),
    );
    match record.status {
        ExecutionStatus::Succeeded => fire_event(
            Arc::clone(&state.subscription_store),
            record.tenant_id.clone(),
            EVENT_EXECUTION_COMPLETED,
            serde_json::json!({"execution_id": &record.id, "workflow_id": &record.workflow_id, "status": "succeeded"}),
        ),
        ExecutionStatus::Failed => fire_event(
            Arc::clone(&state.subscription_store),
            record.tenant_id.clone(),
            EVENT_EXECUTION_FAILED,
            serde_json::json!({"execution_id": &record.id, "workflow_id": &record.workflow_id, "status": "failed"}),
        ),
        ExecutionStatus::Cancelled => fire_event(
            Arc::clone(&state.subscription_store),
            record.tenant_id.clone(),
            EVENT_EXECUTION_CANCELLED,
            serde_json::json!({"execution_id": &record.id, "workflow_id": &record.workflow_id, "status": "cancelled"}),
        ),
        _ => {}
    }
    Ok((StatusCode::ACCEPTED, Json(record)))
}

async fn start_execution_batch(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Json(body): Json<BatchStartBody>,
) -> Result<(StatusCode, Json<Vec<ExecutionRecord>>), ApiError> {
    if DRAINING.load(Ordering::Relaxed) {
        return Err(ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: "Server is shutting down; new executions are not accepted.".to_string(),
        });
    }
    if body.requests.len() > 20 {
        return Err(ApiError::bad_request(
            "Batch size limited to 20 executions.",
        ));
    }
    let mut results = Vec::with_capacity(body.requests.len());
    for mut req in body.requests {
        req.tenant_id = effective_tenant_id(&claims, &req.tenant_id);
        req.graph = strip_injected_sub_graphs(req.graph);
        req.runtime_graph =
            Some(prepare_runtime_graph(&req.graph, &state, &req.tenant_id, DEFAULT_SET).await);
        let record = state.execution_service.start(req).await?;
        METRIC_EXEC_STARTED.fetch_add(1, Ordering::Relaxed);
        state.audit_store.record(
            &record.tenant_id,
            audit_action::EXECUTION_STARTED,
            "execution",
            &record.id,
            None,
        );
        results.push(record);
    }
    Ok((StatusCode::ACCEPTED, Json(results)))
}

async fn list_executions(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Query(query): Query<ListExecutionsQuery>,
) -> Result<(axum::http::HeaderMap, Json<Vec<ExecutionSummary>>), ApiError> {
    let tenant_id = effective_tenant_id(&claims, &query.tenant_id);
    let records = state.execution_service.list(&tenant_id).await?;
    let filtered: Vec<_> = records
        .into_iter()
        .filter(|r| {
            query
                .workflow_id
                .as_ref()
                .is_none_or(|id| &r.workflow_id == id)
        })
        .filter(|r| {
            query
                .label
                .as_ref()
                .is_none_or(|l| r.label.as_deref() == Some(l.as_str()))
        })
        .filter(|r| {
            query.status.as_ref().is_none_or(|s| {
                format!("{:?}", r.status).to_lowercase() == s.to_lowercase() ||
            // match the canonical string forms too
            matches!((&r.status, s.as_str()),
                (execution_core::ExecutionStatus::Running, "running") |
                (execution_core::ExecutionStatus::WaitingApproval, "waiting_approval") |
                (execution_core::ExecutionStatus::Succeeded, "succeeded") |
                (execution_core::ExecutionStatus::Failed, "failed") |
                (execution_core::ExecutionStatus::Cancelled, "cancelled")
            )
            })
        })
        .filter(|r| {
            query.search.as_ref().is_none_or(|s| {
                let s = s.to_lowercase();
                r.id.to_lowercase().starts_with(&s)
                    || r.label
                        .as_deref()
                        .is_some_and(|l| l.to_lowercase().contains(&s))
            })
        })
        .collect();
    let total = filtered.len();
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(100).min(500);
    let page = filtered.into_iter().skip(offset).take(limit).collect();
    let mut headers = axum::http::HeaderMap::new();
    if let Ok(v) = total.to_string().parse() {
        headers.insert("X-Total-Count", v);
    }
    Ok((headers, Json(page)))
}

/// SSE stream that pushes the full execution list every 2 seconds.
/// Clients connect once and receive `update` events with the serialised list.
/// The stream runs until the client disconnects; fixed-segment `/stream` takes
/// priority over the `/:execution_id` param route in Axum.
async fn list_executions_stream(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Query(query): Query<ListExecutionsQuery>,
) -> Sse<ReceiverStream<Result<Event, Infallible>>> {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let tenant_id = effective_tenant_id(&claims, &query.tenant_id);

    tokio::spawn(async move {
        loop {
            let records = match state.execution_service.list(&tenant_id).await {
                Ok(r) => r,
                Err(_) => break,
            };
            let filtered: Vec<_> = records
                .into_iter()
                .filter(|r| {
                    query
                        .workflow_id
                        .as_ref()
                        .is_none_or(|id| &r.workflow_id == id)
                })
                .filter(|r| {
                    query
                        .label
                        .as_ref()
                        .is_none_or(|l| r.label.as_deref() == Some(l.as_str()))
                })
                .collect();

            if let Ok(data) = serde_json::to_string(&filtered) {
                if tx
                    .send(Ok(Event::default().event("update").data(data)))
                    .await
                    .is_err()
                {
                    break;
                }
            }

            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    });

    Sse::new(ReceiverStream::new(rx)).keep_alive(KeepAlive::default())
}

async fn get_execution(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(execution_id): Path<String>,
    Query(query): Query<GetExecutionQuery>,
) -> Result<Json<ExecutionRecord>, ApiError> {
    let tenant_id = effective_tenant_id(&claims, &query.tenant_id);
    let mut record = state
        .execution_service
        .get(&tenant_id, &execution_id)
        .await?;
    if record.status == ExecutionStatus::Running
        && state.approval_gate.is_waiting(&execution_id).await
    {
        record.status = ExecutionStatus::WaitingApproval;
    }
    Ok(Json(record))
}

async fn delete_execution(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(execution_id): Path<String>,
    Query(query): Query<GetExecutionQuery>,
) -> Result<StatusCode, ApiError> {
    let tenant_id = effective_tenant_id(&claims, &query.tenant_id);
    // Only allow deleting terminal-state executions
    let record = state
        .execution_service
        .get(&tenant_id, &execution_id)
        .await?;
    if matches!(
        record.status,
        ExecutionStatus::Running | ExecutionStatus::WaitingApproval
    ) {
        return Err(ApiError::bad_request(
            "Cannot delete a running execution. Cancel it first.",
        ));
    }
    state
        .execution_service
        .delete(&tenant_id, &execution_id)
        .await?;
    state.audit_store.record(
        &tenant_id,
        "EXECUTION_DELETED",
        "execution",
        &execution_id,
        None,
    );
    Ok(StatusCode::NO_CONTENT)
}

async fn patch_execution_label(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(execution_id): Path<String>,
    Json(body): Json<PatchExecutionBody>,
) -> Result<StatusCode, ApiError> {
    let tenant_id = effective_tenant_id(&claims, &body.tenant_id);
    state
        .execution_service
        .set_label(&tenant_id, &execution_id, body.label)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_execution_note_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(execution_id): Path<String>,
    Json(body): Json<SetExecutionNoteBody>,
) -> Result<impl IntoResponse, ApiError> {
    require_write(&claims)?;
    let tenant_id = effective_tenant_id(&claims, &body.tenant_id);
    state
        .execution_service
        .set_note(&tenant_id, &execution_id, body.note.clone())
        .await?;
    Ok(Json(serde_json::json!({ "ok": true, "note": body.note })))
}

async fn star_execution_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(execution_id): Path<String>,
    Query(query): Query<TenantQuery>,
) -> Result<impl IntoResponse, ApiError> {
    require_write(&claims)?;
    let tenant_id = effective_tenant_id(&claims, &query.tenant_id);
    state
        .execution_service
        .set_starred(&tenant_id, &execution_id, true)
        .await?;
    Ok(Json(serde_json::json!({ "ok": true, "starred": true })))
}

async fn unstar_execution_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(execution_id): Path<String>,
    Query(query): Query<TenantQuery>,
) -> Result<impl IntoResponse, ApiError> {
    require_write(&claims)?;
    let tenant_id = effective_tenant_id(&claims, &query.tenant_id);
    state
        .execution_service
        .set_starred(&tenant_id, &execution_id, false)
        .await?;
    Ok(Json(serde_json::json!({ "ok": true, "starred": false })))
}

async fn execution_events(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(execution_id): Path<String>,
    Query(query): Query<GetExecutionQuery>,
) -> Sse<ReceiverStream<Result<Event, Infallible>>> {
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let tenant_id = effective_tenant_id(&claims, &query.tenant_id);

    tokio::spawn(async move {
        // Live push: forward fine-grained events (node completions now, tokens
        // later) from the in-memory bus the instant they happen. A slow poll
        // still runs for the reconnect-safe full snapshot and terminal
        // detection, so a subscriber that connected mid-run (and missed earlier
        // bus events) resyncs within 1.5s.
        let mut bus_rx = crate::execution_bus::subscribe(&execution_id);
        let mut poll = tokio::time::interval(std::time::Duration::from_millis(1500));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                ev = bus_rx.recv() => match ev {
                    Ok(e) => {
                        if tx.send(Ok(Event::default().event(e.event).data(e.data))).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => { /* poll resyncs */ }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        // Execution finished; emit a final snapshot then stop.
                        if let Ok(record) = state.execution_service.get(&tenant_id, &execution_id).await {
                            if let Ok(data) = serde_json::to_string(&record) {
                                let _ = tx.send(Ok(Event::default().event("update").data(data))).await;
                            }
                        }
                        break;
                    }
                },
                _ = poll.tick() => {
                    let record = match state.execution_service.get(&tenant_id, &execution_id).await {
                        Ok(mut r) => {
                            if r.status == ExecutionStatus::Running
                                && state.approval_gate.is_waiting(&execution_id).await
                            {
                                r.status = ExecutionStatus::WaitingApproval;
                            }
                            r
                        }
                        Err(_) => break,
                    };
                    let terminal = matches!(
                        record.status,
                        ExecutionStatus::Succeeded | ExecutionStatus::Failed | ExecutionStatus::Cancelled
                    );
                    if let Ok(data) = serde_json::to_string(&record) {
                        if tx.send(Ok(Event::default().event("update").data(data))).await.is_err() {
                            break;
                        }
                    }
                    if terminal {
                        break;
                    }
                }
            }
        }
    });

    Sse::new(ReceiverStream::new(rx)).keep_alive(KeepAlive::default())
}

async fn resolve_approval_or_resume(
    state: &AppState,
    claims: &Option<Claims>,
    execution_id: &str,
    body: &ApprovalBody,
    approved: bool,
) -> Result<String, ApiError> {
    let body_tenant = body.tenant_id.as_deref().unwrap_or("");
    let effective_tenant = effective_tenant_id(claims, body_tenant);

    // 1. Prefer durable suspension resume (survives process restarts and works
    //    across instances). Enforce tenant isolation whenever authenticated or
    //    a tenant_id is supplied; only allow id-only lookup in unauthenticated
    //    dev/test mode when no tenant was specified.
    let durable_target = if !effective_tenant.is_empty() {
        state
            .execution_service
            .get(&effective_tenant, execution_id)
            .await
            .ok()
            .filter(|rec| rec.status == ExecutionStatus::WaitingApproval)
    } else if claims.is_none() {
        state
            .execution_service
            .get_suspended_by_id(execution_id)
            .await
            .ok()
    } else {
        None
    };

    if let Some(record) = durable_target {
        let persisted_graph = strip_injected_sub_graphs(record.graph.clone());
        let runtime_graph =
            prepare_runtime_graph(&persisted_graph, state, &record.tenant_id, DEFAULT_SET).await;
        state
            .execution_service
            .resume_suspended(&record.tenant_id, &record.id, approved, Some(runtime_graph))
            .await
            .map_err(|_| ApiError {
                status: StatusCode::NOT_FOUND,
                message: "NoApprovalPending".to_string(),
            })?;
        return Ok(record.tenant_id);
    }

    // 2. Fallback to process-local ApprovalGate (legacy / direct gate tests).
    state
        .approval_gate
        .resolve(execution_id, approved)
        .await
        .map_err(|e| match e {
            GateError::NotFound => ApiError {
                status: StatusCode::NOT_FOUND,
                message: "NoApprovalPending".to_string(),
            },
        })?;
    Ok(effective_tenant)
}

async fn approve_execution(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(execution_id): Path<String>,
    Json(body): Json<ApprovalBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let audit_tenant =
        resolve_approval_or_resume(&state, &claims, &execution_id, &body, true).await?;
    let comment_meta = body
        .comment
        .as_ref()
        .map(|c| serde_json::json!({ "comment": c }));
    state.audit_store.record(
        &audit_tenant,
        audit_action::EXECUTION_APPROVED,
        "execution",
        &execution_id,
        comment_meta,
    );
    Ok(Json(
        serde_json::json!({ "ok": true, "comment": body.comment }),
    ))
}

async fn reject_execution(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(execution_id): Path<String>,
    Json(body): Json<ApprovalBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let audit_tenant =
        resolve_approval_or_resume(&state, &claims, &execution_id, &body, false).await?;
    let comment_meta = body
        .comment
        .as_ref()
        .map(|c| serde_json::json!({ "comment": c }));
    state.audit_store.record(
        &audit_tenant,
        audit_action::EXECUTION_REJECTED,
        "execution",
        &execution_id,
        comment_meta,
    );
    Ok(Json(
        serde_json::json!({ "ok": true, "comment": body.comment }),
    ))
}

async fn cancel_execution(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(execution_id): Path<String>,
    Json(body): Json<CancelExecutionBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let tenant_id = effective_tenant_id(&claims, &body.tenant_id);
    state
        .execution_service
        .cancel(&tenant_id, &execution_id)
        .await
        .map_err(|_| ApiError {
            status: StatusCode::NOT_FOUND,
            message: "ExecutionNotFound".to_string(),
        })?;
    state.audit_store.record(
        &tenant_id,
        audit_action::EXECUTION_CANCELLED,
        "execution",
        &execution_id,
        None,
    );
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn get_browser_artifact(
    Extension(claims): Extension<Option<Claims>>,
    Path(artifact_id): Path<String>,
) -> Result<Response, ApiError> {
    let tenant_id = effective_tenant_id(&claims, "");
    let base_url = std::env::var("BROWSER_RUNTIME_BASE_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: "BrowserRuntimeUnavailable".to_string(),
        })?;
    let token = std::env::var("BROWSER_RUNTIME_AUTH_TOKEN")
        .ok()
        .filter(|value| value.len() >= 32)
        .ok_or_else(|| ApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: "BrowserRuntimeUnavailable".to_string(),
        })?;
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let response = CLIENT
        .get_or_init(reqwest::Client::new)
        .get(format!(
            "{}/v1/artifacts/{artifact_id}",
            base_url.trim_end_matches('/')
        ))
        .bearer_auth(token)
        .header("x-trigix-tenant-id", tenant_id)
        .send()
        .await
        .map_err(|_| ApiError {
            status: StatusCode::BAD_GATEWAY,
            message: "BrowserRuntimeUnavailable".to_string(),
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(ApiError {
            status: StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            message: if status.as_u16() == 404 {
                "BrowserArtifactNotFound".to_string()
            } else {
                "BrowserArtifactUnavailable".to_string()
            },
        });
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let body = response.bytes().await.map_err(|_| ApiError {
        status: StatusCode::BAD_GATEWAY,
        message: "BrowserArtifactUnavailable".to_string(),
    })?;
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", content_type)
        .header("cache-control", "private, no-store")
        .body(axum::body::Body::from(body))
        .map_err(|_| ApiError {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "BrowserArtifactResponseFailed".to_string(),
        })
}

async fn cancel_all_running_executions(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Json(body): Json<CancelExecutionBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let tenant_id = effective_tenant_id(&claims, &body.tenant_id);
    let count = state
        .execution_service
        .cancel_all_running(&tenant_id)
        .await?;
    state.audit_store.record(
        &tenant_id,
        audit_action::EXECUTION_CANCELLED,
        "execution",
        "*",
        Some(serde_json::json!({ "bulk_cancel": count })),
    );
    Ok(Json(serde_json::json!({ "cancelled": count })))
}

async fn retry_execution(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(execution_id): Path<String>,
    Json(body): Json<RetryExecutionBody>,
) -> Result<(StatusCode, Json<ExecutionRecord>), ApiError> {
    let tenant_id = effective_tenant_id(&claims, &body.tenant_id);
    let original = state
        .execution_service
        .get(&tenant_id, &execution_id)
        .await?;
    let persisted_graph = strip_injected_sub_graphs(original.graph.clone());
    let runtime_graph =
        prepare_runtime_graph(&persisted_graph, &state, &original.tenant_id, DEFAULT_SET).await;
    let seed_nodes = if body.resume_from_checkpoint {
        original
            .node_results
            .iter()
            .filter(|nr| {
                matches!(
                    nr.status,
                    execution_core::NodeStatus::Succeeded | execution_core::NodeStatus::Skipped
                )
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let record = state
        .execution_service
        .start_from_checkpoint(
            StartExecutionRequest {
                tenant_id: original.tenant_id.clone(),
                workflow_id: original.workflow_id.clone(),
                workflow_version_id: original.workflow_version_id.clone(),
                graph: persisted_graph,
                runtime_graph: Some(runtime_graph),
                input_json: body
                    .input_json
                    .clone()
                    .unwrap_or_else(|| original.input_json.clone()),
                label: body.label.clone().or_else(|| original.label.clone()),
                callback_url: None,
                trigger_type: Some("retry".to_string()),
                dry_run: false,
                retried_from: Some(execution_id.clone()),
            },
            seed_nodes,
        )
        .await?;
    state.audit_store.record(
        &tenant_id,
        audit_action::EXECUTION_RETRIED,
        "execution",
        &record.id,
        Some(serde_json::json!({
            "retried_from": execution_id,
            "resume_from_checkpoint": body.resume_from_checkpoint,
        })),
    );
    Ok((StatusCode::CREATED, Json(record)))
}

async fn list_schedules(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Query(query): Query<CredentialQuery>,
) -> Json<Vec<crate::scheduler::ScheduleSummary>> {
    let tenant_id = effective_tenant_id(&claims, &query.tenant_id);
    Json(state.schedule_store.list(&tenant_id))
}

async fn pause_schedule_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(version_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_write(&claims)?;
    let found = state.schedule_store.set_paused(&version_id, true);
    if found {
        Ok(Json(
            serde_json::json!({"ok": true, "paused": true, "workflow_version_id": version_id}),
        ))
    } else {
        Err(ApiError::not_found("schedule"))
    }
}

async fn resume_schedule_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Path(version_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    require_write(&claims)?;
    let found = state.schedule_store.set_paused(&version_id, false);
    if found {
        Ok(Json(
            serde_json::json!({"ok": true, "paused": false, "workflow_version_id": version_id}),
        ))
    } else {
        Err(ApiError::not_found("schedule"))
    }
}

async fn execution_stats_handler(
    State(state): State<AppState>,
    Extension(claims): Extension<Option<Claims>>,
    Query(query): Query<TenantQuery>,
) -> Result<Json<ExecutionStats>, ApiError> {
    let tenant_id = effective_tenant_id(&claims, &query.tenant_id);
    let all = state.execution_service.list(&tenant_id).await?;
    let mut stats = ExecutionStats {
        total: all.len() as u64,
        running: 0,
        waiting_approval: 0,
        succeeded: 0,
        failed: 0,
        cancelled: 0,
        by_trigger: std::collections::HashMap::new(),
        avg_duration_secs: None,
    };
    let mut duration_sum = 0u64;
    let mut duration_count = 0u64;
    for e in &all {
        match e.status {
            execution_core::ExecutionStatus::Running => stats.running += 1,
            execution_core::ExecutionStatus::WaitingApproval => stats.waiting_approval += 1,
            execution_core::ExecutionStatus::Succeeded => stats.succeeded += 1,
            execution_core::ExecutionStatus::Failed => stats.failed += 1,
            execution_core::ExecutionStatus::Cancelled => stats.cancelled += 1,
        }
        let trigger = e.trigger_type.as_deref().unwrap_or("manual").to_string();
        *stats.by_trigger.entry(trigger).or_insert(0) += 1;
        if let Some(fin) = e.finished_at {
            duration_sum += fin.saturating_sub(e.started_at);
            duration_count += 1;
        }
    }
    if duration_count > 0 {
        stats.avg_duration_secs = Some(duration_sum as f64 / duration_count as f64);
    }
    Ok(Json(stats))
}

// ── Node-type analytics ───────────────────────────────────────────────────

async fn cron_preview_handler(Json(req): Json<CronPreviewRequest>) -> impl IntoResponse {
    use chrono::Utc;
    use cron::Schedule;
    use std::str::FromStr;

    let count = req.count.min(10);
    match Schedule::from_str(&req.expression) {
        Err(e) => Json(CronPreviewResponse {
            next_times: vec![],
            error: Some(format!("Invalid expression: {e}")),
        }),
        Ok(schedule) => {
            let times: Vec<String> = schedule
                .upcoming(Utc)
                .take(count)
                .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
                .collect();
            Json(CronPreviewResponse {
                next_times: times,
                error: None,
            })
        }
    }
}

// ── Test Cases ──────────────────────────────────────────────────────────────

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/browser/artifacts/:artifact_id",
            get(get_browser_artifact),
        )
        .route("/v1/executions", get(list_executions).post(start_execution))
        .route("/v1/executions/batch", post(start_execution_batch))
        .route("/v1/executions/stats", get(execution_stats_handler))
        .route("/v1/executions/stream", get(list_executions_stream))
        .route(
            "/v1/executions/cancel-running",
            post(cancel_all_running_executions),
        )
        .route(
            "/v1/executions/:execution_id",
            get(get_execution)
                .delete(delete_execution)
                .patch(patch_execution_label),
        )
        .route(
            "/v1/executions/:execution_id/note",
            post(set_execution_note_handler),
        )
        .route(
            "/v1/executions/:execution_id/star",
            post(star_execution_handler),
        )
        .route(
            "/v1/executions/:execution_id/unstar",
            post(unstar_execution_handler),
        )
        .route("/v1/executions/:execution_id/events", get(execution_events))
        .route(
            "/v1/executions/:execution_id/approve",
            get(method_not_allowed).post(approve_execution),
        )
        .route(
            "/v1/executions/:execution_id/reject",
            get(method_not_allowed).post(reject_execution),
        )
        .route(
            "/v1/executions/:execution_id/cancel",
            get(method_not_allowed).post(cancel_execution),
        )
        .route(
            "/v1/executions/:execution_id/retry",
            get(method_not_allowed).post(retry_execution),
        )
        .route("/v1/schedules", get(list_schedules))
        .route(
            "/v1/schedules/:version_id/pause",
            post(pause_schedule_handler),
        )
        .route(
            "/v1/schedules/:version_id/resume",
            post(resume_schedule_handler),
        )
        .route("/v1/cron/preview", post(cron_preview_handler))
}

#[cfg(test)]
mod tests {
    use crate::http::*;
    use axum::body::{to_bytes, Body};
    use axum::http::Request;

    // Tests that POST to the start-execution path read the process-global
    // `DRAINING` flag. `drain_mode_rejects_new_executions` flips it true for a
    // window, so serialize all start-execution tests through this lock to keep
    // them deterministic under cargo's parallel test runner.
    static START_EXEC_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    use axum::http::StatusCode;
    use serde_json::json;
    use tower::ServiceExt;

    #[tokio::test]
    async fn starts_and_gets_execution_over_http() {
        let _drain_guard = START_EXEC_TEST_LOCK.lock().await;
        let app = router();
        // Use trigger → transform so we can verify node-output template resolution
        // without requiring an external AI runtime.
        let request_body = json!({
            "tenant_id": "tenant-1",
            "workflow_id": "workflow-1",
            "workflow_version_id": "version-1",
            "graph": {
                "workflow_version_id": "version-1",
                "nodes": [
                    {"id": "trigger", "type": "trigger"},
                    {"id": "xform", "type": "transform",
                     "config": {"template": {"result": "{{input.lead_id}}"}}}
                ],
                "edges": [
                    {"source": "trigger", "target": "xform"}
                ]
            },
            "input_json": "{\"lead_id\":\"lead-1\"}"
        });

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions")
                    .header("content-type", "application/json")
                    .body(Body::from(request_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::ACCEPTED);

        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(payload["tenant_id"], "tenant-1");
        assert_eq!(payload["workflow_id"], "workflow-1");
        assert_eq!(payload["workflow_version_id"], "version-1");
        assert_eq!(payload["status"], "running");

        let execution_id = payload["id"].as_str().unwrap().to_string();

        // Wait for background execution to complete
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/executions?tenant_id=tenant-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(payload.as_array().unwrap().len(), 1);
        assert_eq!(payload[0]["id"], execution_id);
        assert_eq!(payload[0]["status"], "succeeded");

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/v1/executions/{execution_id}?tenant_id=tenant-1"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(payload["id"], execution_id);
        assert_eq!(payload["status"], "succeeded");
        assert_eq!(payload["node_results"][0]["node_id"], "trigger");
        assert_eq!(payload["node_results"][0]["node_type"], "trigger");
        assert_eq!(payload["node_results"][0]["status"], "succeeded");
        // Transform output should contain the resolved input value
        let xform_out: serde_json::Value = serde_json::from_str(
            payload["node_results"][1]["output_json"]
                .as_str()
                .unwrap_or("{}"),
        )
        .unwrap();
        assert_eq!(xform_out["result"], "lead-1");
    }

    #[tokio::test]
    async fn approval_node_waits_and_resumes_on_approve() {
        let _drain_guard = START_EXEC_TEST_LOCK.lock().await;
        let app = router();

        let request_body = json!({
            "tenant_id": "tenant-1",
            "workflow_id": "workflow-1",
            "workflow_version_id": "version-a",
            "graph": {
                "workflow_version_id": "version-a",
                "nodes": [
                    {"id": "trigger", "type": "trigger"},
                    {"id": "approve", "type": "approval"}
                ],
                "edges": [{"source": "trigger", "target": "approve"}]
            },
            "input_json": "{}"
        });

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions")
                    .header("content-type", "application/json")
                    .body(Body::from(request_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["status"], "running");
        let execution_id = payload["id"].as_str().unwrap().to_string();

        // Give the executor time to reach the approval node
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // Status should be waiting_approval
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/v1/executions/{execution_id}?tenant_id=tenant-1"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["status"], "waiting_approval");

        // Approve
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/executions/{execution_id}/approve"))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({"tenant_id": "tenant-1"}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // Wait for the execution to complete
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/v1/executions/{execution_id}?tenant_id=tenant-1"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["status"], "succeeded");
    }

    #[tokio::test]
    async fn approval_node_fails_on_reject() {
        let _drain_guard = START_EXEC_TEST_LOCK.lock().await;
        let app = router();

        let request_body = json!({
            "tenant_id": "tenant-1",
            "workflow_id": "workflow-1",
            "workflow_version_id": "version-b",
            "graph": {
                "workflow_version_id": "version-b",
                "nodes": [
                    {"id": "trigger", "type": "trigger"},
                    {"id": "approve", "type": "approval"}
                ],
                "edges": [{"source": "trigger", "target": "approve"}]
            },
            "input_json": "{}"
        });

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions")
                    .header("content-type", "application/json")
                    .body(Body::from(request_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();

        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let execution_id = payload["id"].as_str().unwrap().to_string();

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // Reject
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/executions/{execution_id}/reject"))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/v1/executions/{execution_id}?tenant_id=tenant-1"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["status"], "failed");
    }

    #[tokio::test]
    async fn approve_returns_404_when_no_pending_approval() {
        let _drain_guard = START_EXEC_TEST_LOCK.lock().await;
        let app = router();
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions/no-such-execution/approve")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn rejects_invalid_graph_over_http() {
        let _drain_guard = START_EXEC_TEST_LOCK.lock().await;
        let app = router();
        let request_body = json!({
            "tenant_id": "tenant-1",
            "workflow_id": "workflow-1",
            "workflow_version_id": "version-1",
            "graph": {
                "workflow_version_id": "version-1",
                "nodes": [
                    {"id": "a", "type": "http"},
                    {"id": "b", "type": "agent"}
                ],
                "edges": [
                    {"source": "a", "target": "b"},
                    {"source": "b", "target": "a"}
                ]
            },
            "input_json": "{}"
        });

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions")
                    .header("content-type", "application/json")
                    .body(Body::from(request_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn credential_reference_resolved_before_execution() {
        let _drain_guard = START_EXEC_TEST_LOCK.lock().await;
        let cred_store = PlatformCredentialStore::default();
        cred_store
            .create("tenant-1", "my-token", "Bearer secret-abc")
            .await
            .unwrap();

        let store = PlatformExecutionStore::memory();
        let gate = Arc::new(ApprovalGate::default());
        let service = ExecutionService::new(
            store.clone(),
            PlatformExecutorClient::inline_with_gate(store.clone(), Arc::clone(&gate)),
        );
        let workflow_service =
            WorkflowService::new(PlatformWorkflowVersionStore::memory_with_dev_seed());
        let app = router_with_services(
            service,
            workflow_service,
            PlatformWebhookStore::default(),
            gate,
            cred_store.clone(),
        );

        // Start execution with a Hash node referencing a credential. Hashing proves
        // the executor receives the resolved plaintext at runtime without echoing
        // plaintext into node output or persisted/returned graphs.
        let request_body = json!({
            "tenant_id": "tenant-1",
            "workflow_id": "workflow-1",
            "workflow_version_id": "version-cred",
            "graph": {
                "workflow_version_id": "version-cred",
                "nodes": [
                    { "id": "trigger", "type": "trigger" },
                    {
                        "id": "digest",
                        "type": "hash",
                        "config": { "operation": "sha256", "input": "{{credential.my-token}}" }
                    }
                ],
                "edges": [{ "source": "trigger", "target": "digest" }]
            },
            "input_json": "{}"
        });

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions")
                    .header("content-type", "application/json")
                    .body(Body::from(request_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body_str = String::from_utf8_lossy(&body);
        assert!(
            !body_str.contains("Bearer secret-abc"),
            "POST /v1/executions response must not expose credential plaintext"
        );
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            payload["graph"]["nodes"][1]["config"]["input"],
            "{{credential.my-token}}"
        );
        let exec_id = payload["id"].as_str().unwrap().to_string();

        // Wait for inline execution to complete and verify both runtime resolution
        // (matching SHA-256 digest) and continued absence of plaintext in GET/store.
        let expected_digest = {
            use sha2::Digest as _;
            hex::encode(sha2::Sha256::digest(b"Bearer secret-abc"))
        };
        let mut completed_payload = serde_json::Value::Null;
        for _ in 0..40 {
            let get_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(format!("/v1/executions/{exec_id}?tenant_id=tenant-1"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let get_bytes = to_bytes(get_resp.into_body(), usize::MAX).await.unwrap();
            let get_str = String::from_utf8_lossy(&get_bytes);
            assert!(
                !get_str.contains("Bearer secret-abc"),
                "GET /v1/executions/:id must not expose credential plaintext"
            );
            completed_payload = serde_json::from_slice(&get_bytes).unwrap();
            if completed_payload["status"] == "succeeded" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(completed_payload["status"], "succeeded");
        assert_eq!(
            completed_payload["graph"]["nodes"][1]["config"]["input"],
            "{{credential.my-token}}"
        );
        let digest_out: serde_json::Value = serde_json::from_str(
            completed_payload["output_json"]
                .as_str()
                .expect("output_json"),
        )
        .unwrap();
        assert_eq!(digest_out["hash"], expected_digest);

        // Rotate the credential and retry the execution: retry must re-resolve the
        // rotated credential rather than replaying stale plaintext, and still never
        // expose plaintext in the persisted or returned graph.
        let creds = cred_store.list("tenant-1").await.unwrap();
        cred_store
            .update(
                "tenant-1",
                &creds[0].id,
                Some("Bearer rotated-xyz"),
                None,
                None,
            )
            .await
            .unwrap();
        let retry_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/executions/{exec_id}/retry"))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({"tenant_id": "tenant-1"}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(retry_resp.status(), StatusCode::CREATED);
        let retry_bytes = to_bytes(retry_resp.into_body(), usize::MAX).await.unwrap();
        let retry_str = String::from_utf8_lossy(&retry_bytes);
        assert!(!retry_str.contains("Bearer rotated-xyz"));
        assert!(!retry_str.contains("Bearer secret-abc"));
        let retry_payload: serde_json::Value = serde_json::from_slice(&retry_bytes).unwrap();
        let retry_id = retry_payload["id"].as_str().unwrap().to_string();

        let rotated_digest = {
            use sha2::Digest as _;
            hex::encode(sha2::Sha256::digest(b"Bearer rotated-xyz"))
        };
        let mut retry_done = serde_json::Value::Null;
        for _ in 0..40 {
            let get_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(format!("/v1/executions/{retry_id}?tenant_id=tenant-1"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let bytes = to_bytes(get_resp.into_body(), usize::MAX).await.unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains("Bearer rotated-xyz"));
            retry_done = serde_json::from_slice(&bytes).unwrap();
            if retry_done["status"] == "succeeded" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(retry_done["status"], "succeeded");
        let retry_out: serde_json::Value =
            serde_json::from_str(retry_done["output_json"].as_str().unwrap()).unwrap();
        assert_eq!(retry_out["hash"], rotated_digest);
    }

    #[tokio::test]
    async fn sub_workflow_uses_real_env_store_guards_cycles_and_never_persists_injected_graph() {
        let _drain_guard = START_EXEC_TEST_LOCK.lock().await;
        let state = default_app_state();
        let tenant = "tenant-sub-env";

        // Populate real tenant env vars in a custom env_set + a credential.
        state
            .env_store
            .set_in(tenant, "staging", "REGION", "cn-bj-1")
            .await
            .unwrap();
        state
            .credential_store
            .create(tenant, "sub-secret", "super-secret-sub")
            .await
            .unwrap();

        // Create grandchild workflow reading both {{env.REGION}} and {{credential.sub-secret}}
        let gc = state
            .workflow_service
            .create_workflow(crate::workflow::CreateWorkflowRequest {
                tenant_id: tenant.to_string(),
                name: "grandchild".to_string(),
                description: None,
                workspace_id: "ws-1".to_string(),
                project_id: "proj-1".to_string(),
                created_by: None,
                folder: None,
            })
            .await
            .unwrap();
        let gc_ver = state
            .workflow_service
            .create_version(
                &gc.id,
                crate::workflow::CreateWorkflowVersionRequest {
                    tenant_id: tenant.to_string(),
                    graph: workflow_core::WorkflowGraph {
                        workflow_version_id: "gc-v1".to_string(),
                        nodes: vec![
                            workflow_core::Node {
                                id: "t".to_string(),
                                node_type: workflow_core::NodeType::Trigger,
                                config: None,
                            },
                            workflow_core::Node {
                                id: "out".to_string(),
                                node_type: workflow_core::NodeType::Hash,
                                config: Some(json!({
                                    "operation": "hmac_sha256",
                                    "input": "{{env.REGION}}",
                                    "key": "{{credential.sub-secret}}"
                                })),
                            },
                        ],
                        edges: vec![workflow_core::Edge {
                            source: "t".to_string(),
                            target: "out".to_string(),
                            condition_label: None,
                        }],
                        input_schema: vec![],
                        output_schema: vec![],
                    },
                    status: None,
                    message: None,
                },
            )
            .await
            .unwrap();
        state
            .workflow_service
            .publish_version(tenant, &gc_ver.id)
            .await
            .unwrap();

        // Create child workflow calling grandchild via SubWorkflow.
        let child = state
            .workflow_service
            .create_workflow(crate::workflow::CreateWorkflowRequest {
                tenant_id: tenant.to_string(),
                name: "child".to_string(),
                description: None,
                workspace_id: "ws-1".to_string(),
                project_id: "proj-1".to_string(),
                created_by: None,
                folder: None,
            })
            .await
            .unwrap();
        let child_ver = state
            .workflow_service
            .create_version(
                &child.id,
                crate::workflow::CreateWorkflowVersionRequest {
                    tenant_id: tenant.to_string(),
                    graph: workflow_core::WorkflowGraph {
                        workflow_version_id: "child-v1".to_string(),
                        nodes: vec![
                            workflow_core::Node {
                                id: "t".to_string(),
                                node_type: workflow_core::NodeType::Trigger,
                                config: None,
                            },
                            workflow_core::Node {
                                id: "call_gc".to_string(),
                                node_type: workflow_core::NodeType::SubWorkflow,
                                config: Some(json!({ "workflow_id": gc.id })),
                            },
                        ],
                        edges: vec![workflow_core::Edge {
                            source: "t".to_string(),
                            target: "call_gc".to_string(),
                            condition_label: None,
                        }],
                        input_schema: vec![],
                        output_schema: vec![],
                    },
                    status: None,
                    message: None,
                },
            )
            .await
            .unwrap();
        state
            .workflow_service
            .publish_version(tenant, &child_ver.id)
            .await
            .unwrap();

        // Create parent workflow calling child.
        let parent = state
            .workflow_service
            .create_workflow(crate::workflow::CreateWorkflowRequest {
                tenant_id: tenant.to_string(),
                name: "parent".to_string(),
                description: None,
                workspace_id: "ws-1".to_string(),
                project_id: "proj-1".to_string(),
                created_by: None,
                folder: None,
            })
            .await
            .unwrap();
        let parent_ver = state
            .workflow_service
            .create_version(
                &parent.id,
                crate::workflow::CreateWorkflowVersionRequest {
                    tenant_id: tenant.to_string(),
                    graph: workflow_core::WorkflowGraph {
                        workflow_version_id: "parent-v1".to_string(),
                        nodes: vec![
                            workflow_core::Node {
                                id: "t".to_string(),
                                node_type: workflow_core::NodeType::Trigger,
                                config: None,
                            },
                            workflow_core::Node {
                                id: "call_child".to_string(),
                                node_type: workflow_core::NodeType::SubWorkflow,
                                config: Some(json!({ "workflow_id": child.id })),
                            },
                        ],
                        edges: vec![workflow_core::Edge {
                            source: "t".to_string(),
                            target: "call_child".to_string(),
                            condition_label: None,
                        }],
                        input_schema: vec![],
                        output_schema: vec![],
                    },
                    status: None,
                    message: None,
                },
            )
            .await
            .unwrap();
        state
            .workflow_service
            .publish_version(tenant, &parent_ver.id)
            .await
            .unwrap();

        // Execute parent via HTTP with custom `env_set: "staging"`.
        let app = build_router(state.clone());
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/workflows/{}/executions", parent.id))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "tenant_id": tenant,
                            "input_json": "{}",
                            "env_set": "staging"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let resp_str = String::from_utf8_lossy(&bytes);
        assert!(
            !resp_str.contains("super-secret-sub"),
            "nested sub-workflow credential plaintext must never leak in response"
        );
        assert!(
            !resp_str.contains("\"_graph\""),
            "injected _graph must not be persisted or returned in ExecutionRecord"
        );
        let started: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let exec_id = started["id"].as_str().unwrap().to_string();

        let expected = {
            use hmac::Mac as _;
            let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(b"super-secret-sub").unwrap();
            mac.update(b"cn-bj-1");
            hex::encode(mac.finalize().into_bytes())
        };
        let mut done = serde_json::Value::Null;
        for _ in 0..40 {
            let get_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(format!("/v1/executions/{exec_id}?tenant_id={tenant}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let get_bytes = to_bytes(get_resp.into_body(), usize::MAX).await.unwrap();
            let get_str = String::from_utf8_lossy(&get_bytes);
            assert!(!get_str.contains("super-secret-sub"));
            assert!(!get_str.contains("\"_graph\""));
            done = serde_json::from_slice(&get_bytes).unwrap();
            if done["status"] == "succeeded" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(done["status"], "succeeded", "execution failed: {done}");
        let out: serde_json::Value =
            serde_json::from_str(done["output_json"].as_str().unwrap()).unwrap();
        assert_eq!(out["output"]["output"]["hash"], expected);

        // Verify cyclic sub-workflow expansion terminates safely (no infinite loop).
        let cyc = state
            .workflow_service
            .create_workflow(crate::workflow::CreateWorkflowRequest {
                tenant_id: tenant.to_string(),
                name: "self-cycle".to_string(),
                description: None,
                workspace_id: "ws-1".to_string(),
                project_id: "proj-1".to_string(),
                created_by: None,
                folder: None,
            })
            .await
            .unwrap();
        let cyc_ver = state
            .workflow_service
            .create_version(
                &cyc.id,
                crate::workflow::CreateWorkflowVersionRequest {
                    tenant_id: tenant.to_string(),
                    graph: workflow_core::WorkflowGraph {
                        workflow_version_id: "cyc-v1".to_string(),
                        nodes: vec![workflow_core::Node {
                            id: "self".to_string(),
                            node_type: workflow_core::NodeType::SubWorkflow,
                            config: Some(json!({ "workflow_id": cyc.id })),
                        }],
                        edges: vec![],
                        input_schema: vec![],
                        output_schema: vec![],
                    },
                    status: None,
                    message: None,
                },
            )
            .await
            .unwrap();
        state
            .workflow_service
            .publish_version(tenant, &cyc_ver.id)
            .await
            .unwrap();
        let expanded = prepare_runtime_graph(&cyc_ver.graph, &state, tenant, "staging").await;
        // First hop expands once, second hop is skipped by cycle guard.
        let inner = &expanded.nodes[0].config.as_ref().unwrap()["_graph"]["nodes"][0]["config"];
        assert!(inner.get("_graph").is_none());
    }

    #[tokio::test]
    async fn external_queue_executor_never_receives_resolved_credential_plaintext() {
        #[derive(Clone, Default)]
        struct RecordingQueueExecutor {
            seen: Arc<std::sync::Mutex<Vec<crate::execution::ExecutionRecord>>>,
        }
        impl crate::execution::ExecutorClient for RecordingQueueExecutor {
            async fn start(
                &self,
                record: &crate::execution::ExecutionRecord,
            ) -> Result<(), crate::execution::ExecutionError> {
                self.seen.lock().unwrap().push(record.clone());
                Ok(())
            }
            fn persists_job_externally(&self) -> bool {
                true
            }
        }

        let exec = RecordingQueueExecutor::default();
        let service = ExecutionService::new(
            crate::execution::MemoryExecutionStore::default(),
            exec.clone(),
        );
        let unresolved = workflow_core::WorkflowGraph {
            workflow_version_id: "v-q".to_string(),
            nodes: vec![workflow_core::Node {
                id: "t".to_string(),
                node_type: workflow_core::NodeType::Trigger,
                config: Some(json!({"api_key": "{{credential.secret}}"})),
            }],
            edges: vec![],
            input_schema: vec![],
            output_schema: vec![],
        };
        let resolved = workflow_core::WorkflowGraph {
            workflow_version_id: "v-q".to_string(),
            nodes: vec![workflow_core::Node {
                id: "t".to_string(),
                node_type: workflow_core::NodeType::Trigger,
                config: Some(json!({"api_key": "plaintext-secret"})),
            }],
            edges: vec![],
            input_schema: vec![],
            output_schema: vec![],
        };
        let rec = service
            .start(StartExecutionRequest {
                tenant_id: "tenant-q".to_string(),
                workflow_id: "wf-q".to_string(),
                workflow_version_id: "v-q".to_string(),
                graph: unresolved,
                runtime_graph: Some(resolved),
                input_json: "{}".to_string(),
                label: None,
                callback_url: None,
                trigger_type: None,
                dry_run: false,
                retried_from: None,
            })
            .await
            .unwrap();
        assert_eq!(
            rec.graph.nodes[0].config.as_ref().unwrap()["api_key"],
            "{{credential.secret}}"
        );
        for _ in 0..20 {
            if !exec.seen.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let queued = exec.seen.lock().unwrap();
        assert_eq!(queued.len(), 1);
        assert_eq!(
            queued[0].graph.nodes[0].config.as_ref().unwrap()["api_key"],
            "{{credential.secret}}"
        );
    }

    #[tokio::test]
    async fn audit_log_records_execution_started() {
        let _drain_guard = START_EXEC_TEST_LOCK.lock().await;
        let app = router();

        let request_body = json!({
            "tenant_id": "tenant-audit",
            "workflow_id": "workflow-1",
            "workflow_version_id": "version-1",
            "graph": {
                "workflow_version_id": "version-1",
                "nodes": [{"id": "trigger", "type": "trigger"}],
                "edges": []
            },
            "input_json": "{}"
        });

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions")
                    .header("content-type", "application/json")
                    .body(Body::from(request_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);

        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/audit-log?tenant_id=tenant-audit")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let events: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let list = events.as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["action"], "execution.started");
        assert_eq!(list[0]["tenant_id"], "tenant-audit");
        assert_eq!(list[0]["resource_type"], "execution");
    }

    #[tokio::test]
    async fn drain_mode_rejects_new_executions() {
        let _drain_guard = START_EXEC_TEST_LOCK.lock().await;
        // Reset drain flag before test (other parallel tests must not interfere)
        super::DRAINING.store(false, std::sync::atomic::Ordering::SeqCst);

        let app = router();
        let body = serde_json::json!({
            "tenant_id": "tenant-drain",
            "workflow_id": "wf-1",
            "workflow_version_id": "v-1",
            "graph": {"workflow_version_id": "v-1", "nodes": [{"id": "t", "type": "trigger"}], "edges": []},
            "input_json": "{}"
        });

        // Should succeed before drain
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);

        // Activate drain mode
        super::DRAINING.store(true, std::sync::atomic::Ordering::SeqCst);

        // Should now return 503
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

        // Also blocks start-from-workflow-version
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/workflow-versions/v-1/executions")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({"tenant_id": "tenant-drain", "input_json": "{}"})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

        // Reset for subsequent tests
        super::DRAINING.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    #[tokio::test]
    async fn quota_exceeded_returns_402() {
        let _drain_guard = START_EXEC_TEST_LOCK.lock().await;
        use crate::billing::{BillingStore, TenantQuota};

        // Build a state where billing quota is exhausted
        let state = super::default_app_state();
        // Set a quota of 0 executions for the test tenant
        let zero_quota = TenantQuota {
            tenant_id: "tenant-quota".to_string(),
            tier: "free".to_string(),
            max_executions_per_month: 0,
            max_concurrent_executions: 10,
            max_workflows: 50,
        };
        state.billing_store.set_quota(zero_quota);

        let app = super::build_router(state);
        let body = json!({
            "tenant_id": "tenant-quota",
            "workflow_id": "wf-1",
            "workflow_version_id": "v-1",
            "graph": {"workflow_version_id": "v-1", "nodes": [{"id": "t", "type": "trigger"}], "edges": []},
            "input_json": "{}"
        });

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::PAYMENT_REQUIRED);
    }

    #[tokio::test]
    async fn durable_approval_survives_process_restart_and_resumes_from_checkpoint() {
        let _drain_guard = START_EXEC_TEST_LOCK.lock().await;

        // Shared durable store backing two independent router instances
        // (instance 1 suspends; instance 2 has a brand-new empty ApprovalGate).
        let shared_store = PlatformExecutionStore::memory();
        let cred_store = PlatformCredentialStore::default();
        let wf_store = PlatformWorkflowVersionStore::memory_with_dev_seed();

        let gate_instance_1 = Arc::new(ApprovalGate::default());
        let service_1 = ExecutionService::new(
            shared_store.clone(),
            PlatformExecutorClient::inline_with_gate(
                shared_store.clone(),
                Arc::clone(&gate_instance_1),
            ),
        );
        let app_1 = router_with_services(
            service_1,
            WorkflowService::new(wf_store.clone()),
            PlatformWebhookStore::default(),
            gate_instance_1,
            cred_store.clone(),
        );

        let request_body = json!({
            "tenant_id": "tenant-1",
            "workflow_id": "wf-durable",
            "workflow_version_id": "v-durable",
            "graph": {
                "workflow_version_id": "v-durable",
                "nodes": [
                    { "id": "trigger", "type": "trigger" },
                    {
                        "id": "prep",
                        "type": "transform",
                        "config": { "template": { "prepared": "{{input.order_id}}" } }
                    },
                    { "id": "approve", "type": "approval" },
                    {
                        "id": "finalize",
                        "type": "transform",
                        "config": {
                            "template": {
                                "order": "{{prep.prepared}}",
                                "approved": "{{approve.approved}}"
                            }
                        }
                    }
                ],
                "edges": [
                    { "source": "trigger", "target": "prep" },
                    { "source": "prep", "target": "approve" },
                    { "source": "approve", "target": "finalize" }
                ]
            },
            "input_json": r#"{"order_id":"ORD-42"}"#
        });

        let start_resp = app_1
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions")
                    .header("content-type", "application/json")
                    .body(Body::from(request_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(start_resp.status(), StatusCode::ACCEPTED);
        let start_json: serde_json::Value =
            serde_json::from_slice(&to_bytes(start_resp.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        let execution_id = start_json["id"].as_str().unwrap().to_string();

        // Wait until durably suspended in the shared store.
        for _ in 0..100 {
            let rec = shared_store.get("tenant-1", &execution_id).await.unwrap();
            if rec.status == ExecutionStatus::WaitingApproval {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let paused = shared_store.get("tenant-1", &execution_id).await.unwrap();
        assert_eq!(paused.status, ExecutionStatus::WaitingApproval);
        assert_eq!(paused.suspended_node_id.as_deref(), Some("approve"));
        assert_eq!(paused.suspension_kind.as_deref(), Some("approval"));
        assert!(
            paused
                .node_results
                .iter()
                .any(|n| n.node_id == "prep" && n.status == execution_core::NodeStatus::Succeeded),
            "upstream prep node must be checkpointed before suspending"
        );
        // Drop instance 1 entirely to simulate process restart.
        drop(app_1);

        // Boot fresh instance 2 with a brand-new empty ApprovalGate.
        let gate_instance_2 = Arc::new(ApprovalGate::default());
        let service_2 = ExecutionService::new(
            shared_store.clone(),
            PlatformExecutorClient::inline_with_gate(
                shared_store.clone(),
                Arc::clone(&gate_instance_2),
            ),
        );
        let app_2 = router_with_services(
            service_2,
            WorkflowService::new(wf_store),
            PlatformWebhookStore::default(),
            gate_instance_2,
            cred_store,
        );

        let approve_resp = app_2
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/executions/{execution_id}/approve"))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({"tenant_id": "tenant-1"}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(approve_resp.status(), StatusCode::OK);

        // Wait for resumed execution to finish on instance 2.
        for _ in 0..100 {
            let rec = shared_store.get("tenant-1", &execution_id).await.unwrap();
            if rec.status == ExecutionStatus::Succeeded {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let done = shared_store.get("tenant-1", &execution_id).await.unwrap();
        assert_eq!(done.status, ExecutionStatus::Succeeded);
        assert!(done.suspended_node_id.is_none());
        let finalize_out: serde_json::Value = serde_json::from_str(
            done.node_results
                .iter()
                .find(|n| n.node_id == "finalize")
                .and_then(|n| n.output_json.as_deref())
                .expect("finalize output"),
        )
        .unwrap();
        assert_eq!(finalize_out["order"], "ORD-42");
        assert_eq!(finalize_out["approved"], "true");
    }

    #[tokio::test]
    async fn durable_wait_duration_suspends_and_auto_resumes_when_due() {
        let _drain_guard = START_EXEC_TEST_LOCK.lock().await;
        let app = router();

        let request_body = json!({
            "tenant_id": "tenant-1",
            "workflow_id": "wf-wait",
            "workflow_version_id": "v-wait",
            "graph": {
                "workflow_version_id": "v-wait",
                "nodes": [
                    { "id": "trigger", "type": "trigger" },
                    { "id": "pause", "type": "wait", "config": { "mode": "duration", "seconds": 1 } },
                    {
                        "id": "after",
                        "type": "transform",
                        "config": { "template": { "waited": "{{pause.waited_secs}}" } }
                    }
                ],
                "edges": [
                    { "source": "trigger", "target": "pause" },
                    { "source": "pause", "target": "after" }
                ]
            },
            "input_json": "{}"
        });

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions")
                    .header("content-type", "application/json")
                    .body(Body::from(request_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let payload: serde_json::Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap()).unwrap();
        let execution_id = payload["id"].as_str().unwrap().to_string();

        // Immediately transitions to durable waiting_approval with resume_at set.
        let mut saw_waiting = false;
        for _ in 0..40 {
            let get_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(format!("/v1/executions/{execution_id}?tenant_id=tenant-1"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let rec: serde_json::Value =
                serde_json::from_slice(&to_bytes(get_resp.into_body(), usize::MAX).await.unwrap())
                    .unwrap();
            if rec["status"] == "waiting_approval" && rec["resume_at"].is_u64() {
                assert_eq!(rec["suspended_node_id"], "pause");
                saw_waiting = true;
                break;
            }
            if rec["status"] == "succeeded" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            saw_waiting,
            "timed wait must suspend durably with resume_at"
        );

        // Wait for background timer runner to claim and resume it.
        let mut final_rec = serde_json::Value::Null;
        for _ in 0..80 {
            let get_resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(format!("/v1/executions/{execution_id}?tenant_id=tenant-1"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            final_rec =
                serde_json::from_slice(&to_bytes(get_resp.into_body(), usize::MAX).await.unwrap())
                    .unwrap();
            if final_rec["status"] == "succeeded" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(final_rec["status"], "succeeded");
    }

    #[tokio::test]
    async fn retry_with_resume_from_checkpoint_preserves_succeeded_nodes() {
        let _drain_guard = START_EXEC_TEST_LOCK.lock().await;
        let app = router();

        // `ok_step` captures input.tag from the original run; `gate_assert`
        // fails when input.allow != "yes". On checkpoint retry with new input
        // `{"tag":"CHANGED","allow":"yes"}`, `ok_step` must be skipped so its
        // checkpointed output keeps `"ORIGINAL"` while `gate_assert` succeeds!
        let request_body = json!({
            "tenant_id": "tenant-1",
            "workflow_id": "wf-cp-retry",
            "workflow_version_id": "v-cp-retry",
            "graph": {
                "workflow_version_id": "v-cp-retry",
                "nodes": [
                    { "id": "trigger", "type": "trigger" },
                    {
                        "id": "ok_step",
                        "type": "transform",
                        "config": { "template": { "tag": "{{input.tag}}" } }
                    },
                    {
                        "id": "gate_assert",
                        "type": "assert",
                        "config": {
                            "condition": "{{input.allow}}",
                            "message": "not allowed yet"
                        }
                    },
                    {
                        "id": "final_step",
                        "type": "transform",
                        "config": { "template": { "preserved_tag": "{{ok_step.tag}}" } }
                    }
                ],
                "edges": [
                    { "source": "trigger", "target": "ok_step" },
                    { "source": "ok_step", "target": "gate_assert" },
                    { "source": "gate_assert", "target": "final_step" }
                ]
            },
            "input_json": r#"{"tag":"ORIGINAL","allow":false}"#
        });

        let start_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions")
                    .header("content-type", "application/json")
                    .body(Body::from(request_body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let start_json: serde_json::Value =
            serde_json::from_slice(&to_bytes(start_resp.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        let orig_id = start_json["id"].as_str().unwrap().to_string();

        // Wait for original run to fail at gate_assert.
        for _ in 0..100 {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(format!("/v1/executions/{orig_id}?tenant_id=tenant-1"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let rec: serde_json::Value =
                serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap())
                    .unwrap();
            if rec["status"] == "failed" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        // Retry with resume_from_checkpoint = true and fixed input.allow = true.
        let retry_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/v1/executions/{orig_id}/retry"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "tenant_id": "tenant-1",
                            "input_json": r#"{"tag":"CHANGED","allow":true}"#,
                            "resume_from_checkpoint": true
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(retry_resp.status(), StatusCode::CREATED);
        let retry_json: serde_json::Value =
            serde_json::from_slice(&to_bytes(retry_resp.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        let retry_id = retry_json["id"].as_str().unwrap().to_string();

        let mut recovered = serde_json::Value::Null;
        for _ in 0..100 {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(format!("/v1/executions/{retry_id}?tenant_id=tenant-1"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            recovered =
                serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap())
                    .unwrap();
            if recovered["status"] == "succeeded" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        assert_eq!(recovered["status"], "succeeded");
        let final_node = recovered["node_results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["node_id"] == "final_step")
            .expect("final_step");
        let final_out: serde_json::Value =
            serde_json::from_str(final_node["output_json"].as_str().unwrap()).unwrap();
        assert_eq!(
            final_out["preserved_tag"], "ORIGINAL",
            "ok_step must be skipped and reuse its original checkpointed output"
        );
    }
}
