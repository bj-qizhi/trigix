// Copyright © 2026 北京祺智科技有限公司. All rights reserved.
// https://www.qzso.com/ · managecode@gmail.com

//! Western LLM nodes (OpenAI, Gemini, Claude).

use super::*;
use crate::runtime::{ExecutionContext, NodeExecutionResult};
use workflow_core::Node;

pub(super) async fn execute_openai(
    node: &Node,
    context: &ExecutionContext,
    http_client: &reqwest::Client,
) -> NodeExecutionResult {
    let config = match node.config.as_ref() {
        Some(c) => c,
        None => return NodeExecutionResult::failed("OpenAI node requires config"),
    };
    let api_key = match config.get("api_key").and_then(|v| v.as_str()) {
        Some(k) => resolve_template(k, context),
        None => return NodeExecutionResult::failed("OpenAI node missing 'api_key'"),
    };
    let model = config
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("gpt-5.4-mini")
        .to_string();
    let prompt = match config.get("prompt_template").and_then(|v| v.as_str()) {
        Some(t) => resolve_template(t, context),
        None => return NodeExecutionResult::failed("OpenAI node missing 'prompt_template'"),
    };
    let system_prompt = config
        .get("system_prompt")
        .and_then(|v| v.as_str())
        .map(|s| resolve_template(s, context))
        .unwrap_or_default();
    let max_tokens: u64 = config
        .get("max_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(1024);
    let temperature: f64 = config
        .get("temperature")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.7);

    let mut messages = Vec::new();
    if !system_prompt.is_empty() {
        messages.push(serde_json::json!({ "role": "system", "content": system_prompt }));
    }
    messages.push(serde_json::json!({ "role": "user", "content": prompt }));

    let payload = serde_json::json!({
        "model": model,
        "messages": messages,
        "max_tokens": max_tokens,
        "temperature": temperature,
    });

    // When someone is watching this execution, stream tokens live; the final
    // output_json is identical to the non-streamed path.
    if super::nodes_stream::streaming_enabled() {
        return match super::nodes_stream::stream_openai_chat(
            http_client,
            "https://api.openai.com/v1/chat/completions",
            &api_key,
            &node.id,
            "OpenAI",
            payload,
        )
        .await
        {
            Ok((content, usage)) => NodeExecutionResult::succeeded(
                serde_json::json!({ "content": content, "model": model, "usage": usage })
                    .to_string(),
            ),
            Err(e) => e,
        };
    }

    let resp = match http_client
        .post("https://api.openai.com/v1/chat/completions")
        .header("Authorization", format!("Bearer {api_key}"))
        .header("Content-Type", "application/json")
        .json(&payload)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return NodeExecutionResult::failed(format!("OpenAI request error: {e}")),
    };

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();

    if !status.is_success() {
        return NodeExecutionResult::failed(format!("OpenAI API {}: {}", status.as_u16(), body));
    }

    let parsed: serde_json::Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => return NodeExecutionResult::failed(format!("OpenAI parse error: {e}")),
    };

    let content = parsed["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let usage = parsed
        .get("usage")
        .cloned()
        .unwrap_or(serde_json::Value::Null);

    NodeExecutionResult::succeeded(
        serde_json::json!({ "content": content, "model": model, "usage": usage }).to_string(),
    )
}

pub(super) async fn execute_gemini(
    node: &Node,
    context: &ExecutionContext,
    http_client: &reqwest::Client,
) -> NodeExecutionResult {
    let config = match node.config.as_ref() {
        Some(c) => c,
        None => return NodeExecutionResult::failed("Gemini node requires config"),
    };
    let api_key = match config.get("api_key").and_then(|v| v.as_str()) {
        Some(k) => resolve_template(k, context),
        None => return NodeExecutionResult::failed("Gemini node missing 'api_key'"),
    };
    let model = config
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("gemini-2.5-flash")
        .to_string();
    let prompt = match config.get("prompt_template").and_then(|v| v.as_str()) {
        Some(t) => resolve_template(t, context),
        None => return NodeExecutionResult::failed("Gemini node missing 'prompt_template'"),
    };
    let system_prompt = config
        .get("system_prompt")
        .and_then(|v| v.as_str())
        .map(|s| resolve_template(s, context))
        .unwrap_or_default();
    let max_tokens: u64 = config
        .get("max_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(1024);
    let temperature: f64 = config
        .get("temperature")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.7);

    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
        model, api_key
    );

    let mut payload = serde_json::json!({
        "contents": [{ "role": "user", "parts": [{ "text": prompt }] }],
        "generationConfig": { "maxOutputTokens": max_tokens, "temperature": temperature }
    });
    if !system_prompt.is_empty() {
        payload["systemInstruction"] = serde_json::json!({ "parts": [{ "text": system_prompt }] });
    }

    // Live streaming when someone is watching; identical final output otherwise.
    if super::nodes_stream::streaming_enabled() {
        let stream_url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{model}:streamGenerateContent?alt=sse&key={api_key}"
        );
        return match super::nodes_stream::stream_gemini_chat(
            http_client,
            &stream_url,
            &node.id,
            "Gemini",
            payload,
        )
        .await
        {
            Ok((content, usage)) => NodeExecutionResult::succeeded(
                serde_json::json!({ "content": content, "model": model, "usage": usage })
                    .to_string(),
            ),
            Err(e) => e,
        };
    }

    let resp = match http_client
        .post(&url)
        .header("Content-Type", "application/json")
        .json(&payload)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return NodeExecutionResult::failed(format!("Gemini request error: {e}")),
    };

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();

    if !status.is_success() {
        return NodeExecutionResult::failed(format!("Gemini API {}: {}", status.as_u16(), body));
    }

    let parsed: serde_json::Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => return NodeExecutionResult::failed(format!("Gemini parse error: {e}")),
    };

    let content = parsed["candidates"][0]["content"]["parts"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let usage = parsed
        .get("usageMetadata")
        .cloned()
        .unwrap_or(serde_json::Value::Null);

    NodeExecutionResult::succeeded(
        serde_json::json!({ "content": content, "model": model, "usage": usage }).to_string(),
    )
}

pub(super) async fn execute_claude(
    node: &Node,
    context: &ExecutionContext,
    http_client: &reqwest::Client,
) -> NodeExecutionResult {
    let config = match node.config.as_ref() {
        Some(c) => c,
        None => return NodeExecutionResult::failed("Claude node requires config"),
    };
    let api_key = match config.get("api_key").and_then(|v| v.as_str()) {
        Some(k) => resolve_template(k, context),
        None => return NodeExecutionResult::failed("Claude node missing 'api_key'"),
    };
    let model = config
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("claude-sonnet-4-6")
        .to_string();
    let prompt = match config.get("prompt_template").and_then(|v| v.as_str()) {
        Some(t) => resolve_template(t, context),
        None => return NodeExecutionResult::failed("Claude node missing 'prompt_template'"),
    };
    let system_prompt = config
        .get("system_prompt")
        .and_then(|v| v.as_str())
        .map(|s| resolve_template(s, context))
        .unwrap_or_default();
    let max_tokens: u64 = config
        .get("max_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(1024);

    let mut payload = serde_json::json!({
        "model": model,
        "max_tokens": max_tokens,
        "messages": [{ "role": "user", "content": prompt }],
    });
    if !system_prompt.is_empty() {
        payload["system"] = serde_json::json!(system_prompt);
    }

    // Live streaming when someone is watching; identical final output otherwise.
    if super::nodes_stream::streaming_enabled() {
        return match super::nodes_stream::stream_claude_chat(
            http_client,
            "https://api.anthropic.com/v1/messages",
            &api_key,
            &node.id,
            "Claude",
            payload,
        )
        .await
        {
            Ok((content, usage)) => NodeExecutionResult::succeeded(
                serde_json::json!({ "content": content, "model": model, "usage": usage })
                    .to_string(),
            ),
            Err(e) => e,
        };
    }

    let resp = match http_client
        .post("https://api.anthropic.com/v1/messages")
        .header("x-api-key", &api_key)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .json(&payload)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return NodeExecutionResult::failed(format!("Claude request error: {e}")),
    };

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();

    if !status.is_success() {
        return NodeExecutionResult::failed(format!("Claude API {}: {}", status.as_u16(), body));
    }

    let parsed: serde_json::Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => return NodeExecutionResult::failed(format!("Claude parse error: {e}")),
    };

    let content = parsed["content"][0]["text"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let usage = parsed
        .get("usage")
        .cloned()
        .unwrap_or(serde_json::Value::Null);

    NodeExecutionResult::succeeded(
        serde_json::json!({ "content": content, "model": model, "usage": usage }).to_string(),
    )
}

#[derive(serde::Serialize)]
struct RagQueryRequest {
    tenant_id: String,
    kb: String,
    query: String,
    top_k: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_score: Option<f64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    rerank: bool,
}

/// Retrieval + generation: same retrieval fields plus the LLM to answer with.
#[derive(Serialize)]
struct RagGenerateRequest {
    tenant_id: String,
    kb: String,
    query: String,
    top_k: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_score: Option<f64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    rerank: bool,
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_prompt: Option<String>,
    max_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    api_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<String>,
}

/// Retrieval-Augmented Generation: query a pgvector knowledge base through the
/// AI runtime (`POST /v1/rag/query`) and return the retrieved chunks as JSON.
/// Downstream nodes can reference them via `{{node_id.results}}`.
pub(super) async fn execute_rag(
    node: &Node,
    context: &ExecutionContext,
    client: &reqwest::Client,
    ai_runtime_base_url: Option<&str>,
) -> NodeExecutionResult {
    let base_url = match ai_runtime_base_url {
        Some(url) => url,
        None => {
            return NodeExecutionResult::failed(
                "RAG node requires AI_RUNTIME_BASE_URL to be configured",
            )
        }
    };
    let cfg = match node.config.as_ref() {
        Some(c) => c,
        None => return NodeExecutionResult::failed("RAG node requires config"),
    };
    let kb = match cfg.get("kb").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => return NodeExecutionResult::failed("RAG node missing 'kb'"),
    };
    let query_tmpl = match cfg.get("query").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => return NodeExecutionResult::failed("RAG node missing 'query'"),
    };
    let query = resolve_template(query_tmpl, context);
    // Always bind RAG queries to the authoritative host execution tenant;
    // ignore any untrusted `tenant_id` in node config to prevent cross-tenant reads.
    let tenant_id = super::authoritative_tenant_id(context);
    let top_k = node_config_u64(node, "top_k").unwrap_or(4).clamp(1, 50);
    let mode = cfg
        .get("mode")
        .and_then(|v| v.as_str())
        .filter(|s| *s == "vector" || *s == "hybrid")
        .map(|s| s.to_string());
    let min_score = cfg.get("min_score").and_then(|v| v.as_f64());
    let rerank = cfg.get("rerank").and_then(|v| v.as_bool()).unwrap_or(false);

    // "generate" mode: retrieve, then have an LLM answer from the chunks — the
    // node returns {answer, sources, usage} instead of raw results. Streams when
    // a sink is active (same SSE frames as the agent, so stream_agent handles it).
    if cfg
        .get("generate")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        let request = RagGenerateRequest {
            tenant_id: tenant_id.clone(),
            kb: kb.clone(),
            query: query.clone(),
            top_k,
            mode: mode.clone(),
            min_score,
            rerank,
            model: cfg
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("claude-sonnet-4-6")
                .to_string(),
            system_prompt: cfg
                .get("system_prompt")
                .and_then(|v| v.as_str())
                .map(|s| resolve_template(s, context))
                .filter(|s| !s.is_empty()),
            max_tokens: node_config_u64(node, "max_tokens").unwrap_or(1024),
            api_key: cfg
                .get("api_key")
                .and_then(|v| v.as_str())
                .map(|s| resolve_template(s, context))
                .filter(|s| !s.is_empty()),
            base_url: cfg
                .get("base_url")
                .and_then(|v| v.as_str())
                .map(|s| resolve_template(s, context))
                .filter(|s| !s.is_empty()),
            provider: cfg
                .get("provider")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        };

        if super::nodes_stream::streaming_enabled() {
            let stream_ep = format!("{}/v1/rag/generate/stream", base_url.trim_end_matches('/'));
            match super::with_ai_runtime_auth(client.post(&stream_ep))
                .json(&request)
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    return match super::nodes_stream::stream_agent(resp, &node.id).await {
                        Ok(output) => NodeExecutionResult::succeeded(output),
                        Err(err) => err,
                    };
                }
                Ok(resp) if super::nodes_stream::is_stream_unsupported_status(resp.status()) => {
                    // Legacy AI Runtime without streaming endpoint: safe fallback below.
                }
                Ok(resp) => {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    return NodeExecutionResult::failed(format!(
                        "AI Runtime stream returned {status}: {body}"
                    ));
                }
                Err(e) => {
                    return NodeExecutionResult::failed(format!(
                        "Failed to reach AI Runtime stream: {e}"
                    ));
                }
            }
        }

        let gen_ep = format!("{}/v1/rag/generate", base_url.trim_end_matches('/'));
        return match super::with_ai_runtime_auth(client.post(&gen_ep))
            .json(&request)
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => match response.text().await {
                Ok(body) => NodeExecutionResult::succeeded(body),
                Err(e) => NodeExecutionResult::failed(format!(
                    "Failed to read RAG generate response: {e}"
                )),
            },
            Ok(response) => {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                NodeExecutionResult::failed(format!("AI Runtime returned {status}: {body}"))
            }
            Err(e) => NodeExecutionResult::failed(format!("Failed to reach AI Runtime: {e}")),
        };
    }

    let endpoint = format!("{}/v1/rag/query", base_url.trim_end_matches('/'));
    let request = RagQueryRequest {
        tenant_id,
        kb,
        query,
        top_k,
        mode,
        min_score,
        rerank,
    };

    match super::with_ai_runtime_auth(client.post(&endpoint))
        .json(&request)
        .send()
        .await
    {
        Ok(response) => {
            if response.status().is_success() {
                match response.text().await {
                    Ok(body) => NodeExecutionResult::succeeded(body),
                    Err(e) => {
                        NodeExecutionResult::failed(format!("Failed to read RAG response: {e}"))
                    }
                }
            } else {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                NodeExecutionResult::failed(format!("AI Runtime returned {status}: {body}"))
            }
        }
        Err(e) => NodeExecutionResult::failed(format!("Failed to reach AI Runtime: {e}")),
    }
}

#[cfg(test)]
mod rag_tests {
    use super::*;
    use workflow_core::NodeType;

    fn ctx() -> ExecutionContext {
        ExecutionContext {
            tenant_id: "tenant-1".into(),
            execution_id: "e1".into(),
            workflow_version_id: "v1".into(),
            input_json: "{\"q\":\"billing\"}".into(),
            node_outputs: Default::default(),
            dry_run: false,
        }
    }

    fn rag_node(config: serde_json::Value) -> Node {
        Node {
            id: "rag1".into(),
            node_type: NodeType::Rag,
            config: Some(config),
        }
    }

    #[tokio::test]
    async fn fails_without_ai_runtime_base_url() {
        let c = reqwest::Client::new();
        let n = rag_node(serde_json::json!({ "kb": "docs", "query": "x" }));
        let r = execute_rag(&n, &ctx(), &c, None).await;
        assert!(r
            .error
            .as_deref()
            .unwrap_or("")
            .contains("AI_RUNTIME_BASE_URL"));
    }

    #[tokio::test]
    async fn fails_without_kb() {
        let c = reqwest::Client::new();
        let n = rag_node(serde_json::json!({ "query": "x" }));
        let r = execute_rag(&n, &ctx(), &c, Some("http://localhost:9")).await;
        assert!(r.error.as_deref().unwrap_or("").contains("kb"));
    }

    #[tokio::test]
    async fn fails_without_query() {
        let c = reqwest::Client::new();
        let n = rag_node(serde_json::json!({ "kb": "docs" }));
        let r = execute_rag(&n, &ctx(), &c, Some("http://localhost:9")).await;
        assert!(r.error.as_deref().unwrap_or("").contains("query"));
    }

    #[tokio::test]
    async fn ingest_fails_without_ai_runtime_base_url() {
        let c = reqwest::Client::new();
        let n = Node {
            id: "i1".into(),
            node_type: NodeType::RagIngest,
            config: Some(serde_json::json!({ "kb": "docs", "doc_id": "d", "text": "x" })),
        };
        let r = execute_rag_ingest(&n, &ctx(), &c, None).await;
        assert!(r
            .error
            .as_deref()
            .unwrap_or("")
            .contains("AI_RUNTIME_BASE_URL"));
    }

    #[tokio::test]
    async fn ingest_fails_without_doc_id() {
        let c = reqwest::Client::new();
        let n = Node {
            id: "i2".into(),
            node_type: NodeType::RagIngest,
            config: Some(serde_json::json!({ "kb": "docs", "text": "x" })),
        };
        let r = execute_rag_ingest(&n, &ctx(), &c, Some("http://localhost:9")).await;
        assert!(r.error.as_deref().unwrap_or("").contains("doc_id"));
    }

    #[tokio::test]
    async fn rag_and_ingest_bind_host_tenant_and_forward_auth_token() {
        use axum::{extract::State, http::HeaderMap, routing::post, Json, Router};
        use std::sync::{Arc, Mutex};

        type CapturedCalls = Arc<Mutex<Vec<(String, Option<String>, serde_json::Value)>>>;

        let captured: CapturedCalls = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route(
                "/v1/rag/query",
                post(
                    |State(cap): State<CapturedCalls>,
                     headers: HeaderMap,
                     Json(body): Json<serde_json::Value>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        cap.lock().unwrap().push(("query".into(), auth, body));
                        Json(serde_json::json!({ "results": [] }))
                    },
                ),
            )
            .route(
                "/v1/rag/ingest",
                post(
                    |State(cap): State<CapturedCalls>,
                     headers: HeaderMap,
                     Json(body): Json<serde_json::Value>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        cap.lock().unwrap().push(("ingest".into(), auth, body));
                        Json(serde_json::json!({ "doc_id": "d1", "chunks": 1 }))
                    },
                ),
            )
            .with_state(Arc::clone(&captured));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let prev_token = std::env::var("AI_RUNTIME_AUTH_TOKEN").ok();
        let test_token = "s1-test-ai-runtime-secret-token-0123456789";
        std::env::set_var("AI_RUNTIME_AUTH_TOKEN", test_token);

        let base = format!("http://{addr}");
        let c = reqwest::Client::new();
        let mut context = ctx();
        context.tenant_id = "tenant-host".into();

        // Attacker attempts to spoof tenant_id in node config.
        let query_node = rag_node(serde_json::json!({
            "kb": "docs",
            "query": "billing",
            "tenant_id": "tenant-victim"
        }));
        let q_res = execution_core::TENANT_ID
            .scope(Some("tenant-host".to_string()), async {
                execute_rag(&query_node, &context, &c, Some(&base)).await
            })
            .await;

        let ingest_node = Node {
            id: "ing1".into(),
            node_type: NodeType::RagIngest,
            config: Some(serde_json::json!({
                "kb": "docs",
                "doc_id": "d1",
                "text": "hello",
                "tenant_id": "tenant-victim"
            })),
        };
        let i_res = execution_core::TENANT_ID
            .scope(Some("tenant-host".to_string()), async {
                execute_rag_ingest(&ingest_node, &context, &c, Some(&base)).await
            })
            .await;

        match prev_token {
            Some(v) => std::env::set_var("AI_RUNTIME_AUTH_TOKEN", v),
            None => std::env::remove_var("AI_RUNTIME_AUTH_TOKEN"),
        }
        server.abort();

        assert!(
            q_res.error.is_none(),
            "unexpected query error: {:?}",
            q_res.error
        );
        assert!(
            i_res.error.is_none(),
            "unexpected ingest error: {:?}",
            i_res.error
        );

        let calls = captured.lock().unwrap();
        assert_eq!(calls.len(), 2);
        for (kind, auth, body) in calls.iter() {
            assert_eq!(
                auth.as_deref(),
                Some(format!("Bearer {test_token}").as_str()),
                "{kind} missing AI_RUNTIME_AUTH_TOKEN bearer header"
            );
            assert_eq!(
                body["tenant_id"], "tenant-host",
                "{kind} must ignore spoofed node config tenant_id"
            );
        }
    }
}

#[derive(serde::Serialize)]
struct RagIngestRequest {
    tenant_id: String,
    kb: String,
    doc_id: String,
    text: String,
    chunk_size: u64,
    overlap: u64,
}

/// Ingest a document into a pgvector knowledge base through the AI runtime
/// (`POST /v1/rag/ingest`): the `text` is chunked, embedded, and stored under
/// `doc_id` (re-ingesting the same doc_id replaces it). Returns `{doc_id, chunks}`.
pub(super) async fn execute_rag_ingest(
    node: &Node,
    context: &ExecutionContext,
    client: &reqwest::Client,
    ai_runtime_base_url: Option<&str>,
) -> NodeExecutionResult {
    let base_url = match ai_runtime_base_url {
        Some(url) => url,
        None => {
            return NodeExecutionResult::failed(
                "RAG Ingest node requires AI_RUNTIME_BASE_URL to be configured",
            )
        }
    };
    let cfg = match node.config.as_ref() {
        Some(c) => c,
        None => return NodeExecutionResult::failed("RAG Ingest node requires config"),
    };
    let kb = match cfg.get("kb").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => return NodeExecutionResult::failed("RAG Ingest node missing 'kb'"),
    };
    let doc_id = match cfg.get("doc_id").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => resolve_template(s, context),
        _ => return NodeExecutionResult::failed("RAG Ingest node missing 'doc_id'"),
    };
    let text_tmpl = match cfg.get("text").and_then(|v| v.as_str()) {
        Some(s) => s,
        None => return NodeExecutionResult::failed("RAG Ingest node missing 'text'"),
    };
    let text = resolve_template(text_tmpl, context);
    // Always bind RAG ingest to the authoritative host execution tenant;
    // ignore any untrusted `tenant_id` in node config to prevent cross-tenant writes.
    let tenant_id = super::authoritative_tenant_id(context);
    let chunk_size = node_config_u64(node, "chunk_size")
        .unwrap_or(1000)
        .clamp(50, 8000);
    let overlap = node_config_u64(node, "overlap")
        .unwrap_or(150)
        .min(chunk_size - 1);

    let endpoint = format!("{}/v1/rag/ingest", base_url.trim_end_matches('/'));
    let request = RagIngestRequest {
        tenant_id,
        kb,
        doc_id,
        text,
        chunk_size,
        overlap,
    };

    match super::with_ai_runtime_auth(client.post(&endpoint))
        .json(&request)
        .send()
        .await
    {
        Ok(response) => {
            if response.status().is_success() {
                match response.text().await {
                    Ok(body) => NodeExecutionResult::succeeded(body),
                    Err(e) => NodeExecutionResult::failed(format!(
                        "Failed to read RAG ingest response: {e}"
                    )),
                }
            } else {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                NodeExecutionResult::failed(format!("AI Runtime returned {status}: {body}"))
            }
        }
        Err(e) => NodeExecutionResult::failed(format!("Failed to reach AI Runtime: {e}")),
    }
}
