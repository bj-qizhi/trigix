// Copyright © 2026 北京祺智科技有限公司. All rights reserved.
// https://www.qzso.com/ · managecode@gmail.com

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use std::convert::Infallible;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use workflow_core::{GraphError, WorkflowGraph};

use crate::executor::DispatchingNodeExecutor;
use crate::runtime::{
    run_workflow_from_checkpoint, CheckpointMode, ExecutionReport, NodeProgressCallback,
    NodeReport, NoopProgress, RuntimeError, TokenSink, TOKEN_SINK,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunExecutionRequest {
    #[serde(default)]
    pub tenant_id: String,
    pub execution_id: String,
    pub graph: WorkflowGraph,
    pub input_json: String,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub prior_results: Vec<NodeReport>,
    #[serde(default)]
    pub durable_suspension: bool,
}

#[derive(Clone)]
struct AppState {
    executor: Arc<DispatchingNodeExecutor>,
    ai_runtime_base_url: Option<String>,
    http_client: reqwest::Client,
    active: Arc<Mutex<HashMap<String, execution_core::CancellationToken>>>,
}

pub fn router() -> Router {
    let ai_runtime_base_url = std::env::var("AI_RUNTIME_BASE_URL").ok();
    router_with_config(ai_runtime_base_url)
}

pub fn router_with_config(ai_runtime_base_url: Option<String>) -> Router {
    let state = AppState {
        executor: Arc::new(DispatchingNodeExecutor::new(ai_runtime_base_url.clone())),
        ai_runtime_base_url,
        http_client: reqwest::Client::new(),
        active: Arc::new(Mutex::new(HashMap::new())),
    };

    Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/executions:run", post(run_execution))
        .route("/v1/run-stream", post(run_execution_stream))
        .route("/v1/executions/:execution_id", delete(cancel_execution))
        .with_state(state)
}

/// Progress callback that forwards each completed node onto the SSE channel so a
/// remote platform can observe the run live (mirrors the platform's inline
/// StoreProgressCallback, but over the wire).
struct ChannelProgress {
    tx: mpsc::Sender<Result<SseEvent, Infallible>>,
}

impl NodeProgressCallback for ChannelProgress {
    fn on_node_complete(&self, report: &NodeReport) {
        if let Ok(report_json) = serde_json::to_string(report) {
            let data = format!(r#"{{"kind":"node","report":{report_json}}}"#);
            let _ = self
                .tx
                .try_send(Ok(SseEvent::default().event("node").data(data)));
        }
    }
}

/// Streaming twin of `run_execution`: emits `data:{"kind":"node"|"token"|
/// "report"|"error", …}` SSE frames so a separate/queue-mode deployment gets the
/// same live node + token updates the inline executor already provides. The
/// buffered `:run` endpoint is unchanged; the platform falls back to it if this
/// stream can't be reached.
async fn run_execution_stream(
    State(state): State<AppState>,
    Json(request): Json<RunExecutionRequest>,
) -> Sse<ReceiverStream<Result<SseEvent, Infallible>>> {
    let (tx, rx) = mpsc::channel::<Result<SseEvent, Infallible>>(256);
    let node_executor = (*state.executor)
        .clone()
        .with_durable_suspension(request.durable_suspension);
    let active = Arc::clone(&state.active);
    let active_key = execution_key(&request.tenant_id, &request.execution_id);
    let cleanup_key = active_key.clone();
    let cancel_token = execution_core::CancellationToken::new();
    if let Ok(mut executions) = active.lock() {
        if let Some(previous) = executions.insert(active_key, cancel_token.clone()) {
            previous.cancel();
        }
    }

    // Cancel the execution if the SSE caller drops the connection mid-stream.
    let disconnect_tx = tx.clone();
    let disconnect_token = cancel_token.clone();
    let disconnect_guard = tokio::spawn(async move {
        tokio::select! {
            _ = disconnect_tx.closed() => disconnect_token.cancel(),
            _ = disconnect_token.cancelled() => {}
        }
    });

    tokio::spawn(async move {
        if let Err(err) = validate_request(&request) {
            let data = serde_json::json!({ "kind": "error", "message": err.message }).to_string();
            let _ = tx.try_send(Ok(SseEvent::default().event("error").data(data)));
            if let Ok(mut executions) = active.lock() {
                executions.remove(&cleanup_key);
            }
            disconnect_guard.abort();
            return;
        }

        let progress = ChannelProgress { tx: tx.clone() };
        let sink_tx = tx.clone();
        let sink: TokenSink = std::sync::Arc::new(move |node_id: &str, delta: &str| {
            let data = serde_json::json!({ "kind": "token", "node_id": node_id, "delta": delta })
                .to_string();
            let _ = sink_tx.try_send(Ok(SseEvent::default().event("token").data(data)));
        });

        let tenant_id = request.tenant_id.clone();
        let result = execution_core::CANCEL_TOKEN
            .scope(
                Some(cancel_token.clone()),
                execution_core::TENANT_ID.scope(
                    Some(tenant_id.clone()),
                    TOKEN_SINK.scope(
                        Some(sink),
                        run_workflow_from_checkpoint(
                            tenant_id,
                            request.execution_id,
                            &request.graph,
                            request.input_json,
                            &node_executor,
                            &progress,
                            request.dry_run,
                            &request.prior_results,
                            CheckpointMode::ResumeSuspended,
                        ),
                    ),
                ),
            )
            .await;

        disconnect_guard.abort();
        if let Ok(mut executions) = active.lock() {
            executions.remove(&cleanup_key);
        }

        let data = match result {
            Ok(report)
                if report.status == execution_core::ExecutionStatus::Cancelled
                    || cancel_token.is_cancelled() =>
            {
                r#"{"kind":"error","message":"ExecutionCancelled"}"#.to_string()
            }
            Ok(report) => match serde_json::to_string(&report) {
                Ok(report_json) => format!(r#"{{"kind":"report","report":{report_json}}}"#),
                Err(_) => r#"{"kind":"error","message":"SerializeReport"}"#.to_string(),
            },
            Err(err) => {
                let message = ApiError::from(err).message;
                serde_json::json!({ "kind": "error", "message": message }).to_string()
            }
        };
        let event = if data.contains(r#""kind":"report""#) {
            "report"
        } else {
            "error"
        };
        let _ = tx.try_send(Ok(SseEvent::default().event(event).data(data)));
    });

    Sse::new(ReceiverStream::new(rx)).keep_alive(KeepAlive::default())
}

async fn healthz() -> &'static str {
    "ok"
}

async fn run_execution(
    State(state): State<AppState>,
    Json(request): Json<RunExecutionRequest>,
) -> Result<Json<ExecutionReport>, ApiError> {
    validate_request(&request)?;

    let node_executor = (*state.executor)
        .clone()
        .with_durable_suspension(request.durable_suspension);
    let active_key = execution_key(&request.tenant_id, &request.execution_id);
    let cancel_token = execution_core::CancellationToken::new();
    if let Ok(mut executions) = state.active.lock() {
        if let Some(previous) = executions.insert(active_key.clone(), cancel_token.clone()) {
            previous.cancel();
        }
    }
    let tenant_id = request.tenant_id.clone();
    let report = execution_core::CANCEL_TOKEN
        .scope(
            Some(cancel_token.clone()),
            execution_core::TENANT_ID.scope(
                Some(tenant_id.clone()),
                run_workflow_from_checkpoint(
                    tenant_id,
                    request.execution_id,
                    &request.graph,
                    request.input_json,
                    &node_executor,
                    &NoopProgress,
                    request.dry_run,
                    &request.prior_results,
                    CheckpointMode::ResumeSuspended,
                ),
            ),
        )
        .await?;
    if let Ok(mut executions) = state.active.lock() {
        executions.remove(&active_key);
    }
    if report.status == execution_core::ExecutionStatus::Cancelled || cancel_token.is_cancelled() {
        return Err(ApiError {
            status: StatusCode::CONFLICT,
            message: "ExecutionCancelled".to_string(),
        });
    }

    Ok(Json(report))
}

async fn cancel_execution(
    State(state): State<AppState>,
    Path(execution_id): Path<String>,
    headers: HeaderMap,
) -> StatusCode {
    let tenant_id = headers
        .get("x-trigix-tenant-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if tenant_id.is_empty() {
        return StatusCode::UNAUTHORIZED;
    }
    let token = state
        .active
        .lock()
        .ok()
        .and_then(|mut executions| executions.remove(&execution_key(tenant_id, &execution_id)));
    if let Some(base_url) = state.ai_runtime_base_url.clone() {
        let client = state.http_client.clone();
        let tenant = tenant_id.to_string();
        let exec_id = execution_id.clone();
        tokio::spawn(async move {
            let url = format!("{}/v1/executions/{exec_id}", base_url.trim_end_matches('/'));
            let _ = crate::executor::with_ai_runtime_auth(client.delete(url))
                .header("x-trigix-tenant-id", tenant)
                .timeout(std::time::Duration::from_secs(3))
                .send()
                .await;
        });
    }
    match token {
        Some(token) => {
            token.cancel();
            StatusCode::NO_CONTENT
        }
        None => StatusCode::NOT_FOUND,
    }
}

fn execution_key(tenant_id: &str, execution_id: &str) -> String {
    format!("{tenant_id}\u{1f}{execution_id}")
}

fn validate_request(request: &RunExecutionRequest) -> Result<(), ApiError> {
    if request.execution_id.is_empty() {
        return Err(ApiError::bad_request("MissingExecution"));
    }
    if request.tenant_id.is_empty() {
        return Err(ApiError::bad_request("MissingTenant"));
    }
    if request.input_json.is_empty() {
        return Err(ApiError::bad_request("MissingInput"));
    }
    serde_json::from_str::<serde_json::Value>(&request.input_json)
        .map_err(|_| ApiError::bad_request("InvalidInput"))?;
    Ok(())
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }
}

impl From<RuntimeError> for ApiError {
    fn from(error: RuntimeError) -> Self {
        let message = match error {
            RuntimeError::InvalidGraph(graph_error) => graph_error_message(graph_error),
            RuntimeError::MissingNode(node_id) => format!("MissingNode({node_id})"),
        };

        Self {
            status: StatusCode::BAD_REQUEST,
            message,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ErrorBody {
                error: self.message,
            }),
        )
            .into_response()
    }
}

fn graph_error_message(error: GraphError) -> String {
    match error {
        GraphError::MissingWorkflowVersion => "MissingWorkflowVersion".to_string(),
        GraphError::EmptyGraph => "EmptyGraph".to_string(),
        GraphError::EmptyNodeId => "EmptyNodeId".to_string(),
        GraphError::DuplicateNode(node_id) => format!("DuplicateNode({node_id})"),
        GraphError::UnknownEdgeSource(node_id) => format!("UnknownEdgeSource({node_id})"),
        GraphError::UnknownEdgeTarget(node_id) => format!("UnknownEdgeTarget({node_id})"),
        GraphError::CycleDetected => "CycleDetected".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use axum::http::StatusCode;
    use execution_core::ExecutionStatus;
    use serde_json::json;
    use tower::ServiceExt;

    fn test_router() -> Router {
        router_with_config(None)
    }

    #[tokio::test]
    async fn runs_trigger_only_execution_over_http() {
        let response = test_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions:run")
                    .header("content-type", "application/json")
                    .body(Body::from(trigger_only_request().to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let payload: ExecutionReport = serde_json::from_slice(&body).unwrap();

        assert_eq!(payload.execution_id, "execution-1");
        assert_eq!(payload.status, ExecutionStatus::Succeeded);
        assert_eq!(payload.node_results.len(), 1);
        assert_eq!(payload.node_results[0].node_id, "trigger");
        // trigger node returns workflow input
        assert_eq!(
            payload.node_results[0].output_json.as_deref(),
            Some(r#"{"lead_id":"lead-1"}"#)
        );
    }

    #[tokio::test]
    async fn agent_node_fails_without_ai_runtime_over_http() {
        let response = test_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions:run")
                    .header("content-type", "application/json")
                    .body(Body::from(valid_request().to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let payload: ExecutionReport = serde_json::from_slice(&body).unwrap();

        // execution fails at agent node because AI Runtime URL is not configured
        assert_eq!(payload.status, ExecutionStatus::Failed);
        assert_eq!(payload.node_results[0].node_id, "trigger");
        assert_eq!(payload.node_results[1].node_id, "agent");
        assert!(payload.node_results[1]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("AI_RUNTIME_BASE_URL"));
    }

    #[tokio::test]
    async fn rejects_invalid_graph_over_http() {
        let request = json!({
            "tenant_id": "tenant-1",
            "execution_id": "execution-1",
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

        let response = test_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/executions:run")
                    .header("content-type", "application/json")
                    .body(Body::from(request.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn streaming_endpoint_emits_node_then_report_events() {
        let response = test_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/run-stream")
                    .header("content-type", "application/json")
                    .body(Body::from(trigger_only_request().to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8_lossy(&body);
        // The trigger node's completion is streamed, then the final report.
        assert!(
            text.contains(r#""kind":"node""#),
            "missing node event: {text}"
        );
        assert!(
            text.contains(r#""node_id":"trigger""#),
            "missing trigger node: {text}"
        );
        assert!(
            text.contains(r#""kind":"report""#),
            "missing report event: {text}"
        );
        // ExecutionStatus serialises lowercase; the run should have succeeded.
        assert!(
            text.contains(r#""status":"succeeded""#),
            "report should be succeeded: {text}"
        );
    }

    #[tokio::test]
    async fn streaming_endpoint_reports_invalid_input() {
        let bad = json!({
            "tenant_id": "tenant-1",
            "execution_id": "execution-1",
            "graph": trigger_only_request()["graph"].clone(),
            "input_json": ""
        });
        let response = test_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/run-stream")
                    .header("content-type", "application/json")
                    .body(Body::from(bad.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();

        // The stream itself opens (200) and carries an error frame.
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(
            text.contains(r#""kind":"error""#),
            "missing error event: {text}"
        );
    }

    #[tokio::test]
    async fn cancellation_endpoint_aborts_an_active_execution() {
        let app = test_router();
        let run_app = app.clone();
        let run = tokio::spawn(async move {
            run_app
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/v1/executions:run")
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({
                                "tenant_id": "tenant-1",
                                "execution_id": "execution-cancel",
                                "graph": {
                                    "workflow_version_id": "version-1",
                                    "nodes": [{"id": "delay", "type": "delay", "config": {"seconds": 5}}],
                                    "edges": []
                                },
                                "input_json": "{}"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap()
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let cancelled = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/v1/executions/execution-cancel")
                    .header("x-trigix-tenant-id", "tenant-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cancelled.status(), StatusCode::NO_CONTENT);
        assert_eq!(run.await.unwrap().status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn streaming_cancellation_endpoint_cancels_active_stream() {
        let app = test_router();
        let run_app = app.clone();
        let response = run_app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/run-stream")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "tenant_id": "tenant-1",
                            "execution_id": "execution-stream-cancel",
                            "graph": {
                                "workflow_version_id": "version-1",
                                "nodes": [{"id": "delay", "type": "delay", "config": {"seconds": 10}}],
                                "edges": []
                            },
                            "input_json": "{}"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let cancelled = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/v1/executions/execution-stream-cancel")
                    .header("x-trigix-tenant-id", "tenant-1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cancelled.status(), StatusCode::NO_CONTENT);

        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(
            text.contains(r#""message":"ExecutionCancelled""#),
            "expected ExecutionCancelled error frame, got: {text}"
        );
    }

    fn trigger_only_request() -> serde_json::Value {
        json!({
            "tenant_id": "tenant-1",
            "execution_id": "execution-1",
            "graph": {
                "workflow_version_id": "version-1",
                "nodes": [{"id": "trigger", "type": "trigger"}],
                "edges": []
            },
            "input_json": "{\"lead_id\":\"lead-1\"}"
        })
    }

    fn valid_request() -> serde_json::Value {
        json!({
            "tenant_id": "tenant-1",
            "execution_id": "execution-1",
            "graph": {
                "workflow_version_id": "version-1",
                "nodes": [
                    {"id": "trigger", "type": "trigger"},
                    {"id": "agent", "type": "agent"}
                ],
                "edges": [
                    {"source": "trigger", "target": "agent"}
                ]
            },
            "input_json": "{\"lead_id\":\"lead-1\"}"
        })
    }
}
