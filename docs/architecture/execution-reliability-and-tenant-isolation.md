# Execution Reliability and Tenant Isolation

## Queue delivery

Redis Streams execution delivery is at-least-once. Workers first reclaim stale
pending entries with `XAUTOCLAIM`, then read new entries with `XREADGROUP`.
`EXEC_QUEUE_RECLAIM_IDLE_MS` controls the stale threshold and defaults to 15
minutes. `EXEC_QUEUE_MAX_RECOVERIES` defaults to 3; jobs exceeding the limit are
written to `af:exec:queue:dead` before the source entry is acknowledged.

Execution terminal state is the idempotency boundary. A reclaimed job whose
Execution is already Succeeded, Failed, or Cancelled is acknowledged without
running Nodes again. State transitions are defined centrally by
`execution_core::ExecutionStatus`.

While a worker owns a long-running job it refreshes the Redis pending-entry idle
time with an `XCLAIM` lease heartbeat. This prevents healthy executions from
being reclaimed merely because a Node runs longer than the reclaim threshold.
PostgreSQL completion uses a compare-and-set update; a concurrent cancellation
or failure wins and late Node results are not persisted over that terminal state.
Successful terminal transitions are also appended to
`af_execution_state_transitions`, providing a durable state-change history for
recovery analysis and audit replay.

## Node handler boundary

`NodeHandlerRegistry` is the Executor's dispatch interface. The built-in
implementation owns the production Node handlers, while runtime policy remains
separate metadata. Retry, timeout, caching, Approval, Wait, and dry-run wrap the
registry rather than being duplicated in individual integrations.

`execution_core` schedules workflow DAGs using a dynamic in-degree ready queue
backed by `FuturesUnordered` rather than level-synchronized `join_all` barriers.
Each downstream Node is dispatched immediately once its own incoming
dependencies resolve (eliminating head-of-line blocking across independent
branches), unreachable branches cascade `Skipped` immediately, and an uncaught
Node failure drops remaining in-flight sibling futures fail-fast.

Streaming Agent (`/v1/nodes/agent/stream`) and RAG generate
(`/v1/rag/generate/stream`) calls only fall back to the buffered endpoint when
an older AI Runtime reports the streaming route unsupported (`404`/`405`/`501`).
Once a streaming request has been accepted, mid-stream errors or truncation fail
directly instead of re-invoking the buffered endpoint, preventing duplicate
execution of non-idempotent Agent tools. In the AI Runtime Agent loop,
malformed OpenAI-compatible tool argument JSON returns a validation error to the
model rather than executing the tool with `{}` and `max_iterations` exhaustion
emits structured `_agent_stop_reason: "max_iterations"` and
`_agent_truncated: true` metadata.

Operators should set the reclaim threshold above the expected maximum healthy
Execution duration.

## Durable suspension and node-level checkpoints

Long-running `Approval` and `Wait` (`mode: "resume"` and `mode: "duration"`)
Nodes no longer pin worker tasks or hold process-local `oneshot` channels /
`sleep` timers across restarts:

- **Suspend and release**: When `durable_suspension` is active, `Approval` and
  `Wait` Nodes return `NodeExecutionResult::suspended(kind, resume_at)`. The
  `execution_core` driver allows any already-active independent sibling branches
  to finish and checkpoint, then returns `ExecutionStatus::WaitingApproval` with
  `ExecutionSuspension { node_id, kind, resume_at }`. The store persists
  completed Node outputs in `af_node_executions` and transitions `af_executions`
  to `waiting_approval` (`suspended_node_id`, `suspension_kind`, `resume_at`,
  added in migration `0079_af_execution_durable_suspension.sql`), releasing the
  worker task immediately.
- **Exactly-once resume**: `POST /v1/executions/{id}/approve`,
  `POST /v1/executions/{id}/reject`, and the background `spawn_wait_resume_runner`
  (querying the partial index `idx_af_executions_due_resume` for
  `resume_at <= now`) atomically claim `waiting_approval -> running` via
  `ExecutionStore::claim_resume`, persist the resolved Node checkpoint, re-resolve
  transient credentials/env/sub-workflows via `prepare_runtime_graph`, and
  re-dispatch via `run_workflow_from_checkpoint` (`CheckpointMode::ResumeSuspended`),
  skipping all previously completed Nodes.
- **Incremental checkpoint recovery**: `POST /v1/executions/{id}/retry` accepts
  `resume_from_checkpoint: true`, seeding the retried Execution with all
  `Succeeded` and `Skipped` Node checkpoints from the original run so only
  failed and unreached Nodes execute.

## Executor egress, SQL, code, and cache boundaries

Outbound HTTP requests from workflow Nodes pass through a shared Rust egress
policy (`services/executor/src/egress.rs`) mirroring the AI Runtime's locked-down
egress model:

- **Default-deny egress**: External HTTP requests are blocked unless the
  destination host is listed in `EXECUTOR_HTTP_ALLOW_HOSTS` or
  `EXECUTOR_HTTP_ALLOW_PUBLIC=true` is explicitly enabled.
- **SSRF and DNS-rebinding defense**: Public egress rejects loopback, private,
  link-local (cloud metadata), CGNAT, IPv4-mapped IPv6, ULA, NAT64, multicast,
  and reserved IP ranges. A custom `reqwest::dns::Resolve` implementation
  validates every resolved address once and hands those exact `SocketAddr`s to
  hyper while preserving `Host` and TLS SNI; literal-IP URLs are checked before
  dispatch across external HTTP Nodes, redirects are disabled (`Policy::none()`),
  and response bodies are bounded to 2 MiB. Operator-configured
  `AI_RUNTIME_BASE_URL` calls use a dedicated internal client.
- **Parameterized SQL and Rhai scope isolation**: PostgreSQL (`database`) and
  MySQL (`mysql`) Nodes reject `{{...}}` template interpolation inside raw SQL
  queries and bind typed values through the `params` array (`$1, $2` / `?`).
  `code` Nodes execute Rhai source verbatim against typed `input` and `nodes`
  scope variables without pre-interpolating templates into script text.
- **Tenant-isolated Node output cache**: `node_cache_key` requires a non-empty
  `tenant_id` (and non-`dry_run` execution) and hashes `tenant_id`,
  `workflow_version_id`, Node type/ID, resolved config, `input_json`, and
  canonically sorted upstream `node_outputs`. Missing tenant scope fails closed
  by bypassing the shared cache.
- **Transient Credential and Sub-Workflow resolution**: Persisted execution
  graphs (`af_executions.graph_json`), API responses (`ExecutionRecord`), SSE
  updates, and Redis Streams queue entries store only unresolved
  `{{credential.*}}` / `{{env.*}}` references with caller-supplied `_graph`
  fields stripped. Credentials, Tenant environment variables (via the live
  `env_store` and requested `env_set`), and nested `SubWorkflow` / `ForEach`
  graphs (bounded depth with cycle protection) are resolved transiently in
  memory immediately before dispatch—including on retries and queue-worker
  dequeues.

## End-to-end active cancellation

Cancellation propagates cooperatively from Platform APIs through Execution
drivers, Node handlers, and external runtimes:

- **Task-local `CancellationToken`**: `execution_core::CANCEL_TOKEN` scopes a
  `tokio_util::sync::CancellationToken` across each workflow run (and any nested
  `SubWorkflow` / `ForEach` invocations). The DAG runner checks the token before
  each level and races `join_all` against `token.cancelled()`, immediately
  dropping in-flight Node futures and returning `ExecutionStatus::Cancelled`.
- **Cross-instance Redis Pub/Sub fan-out**: Platform executions register an RAII
  `CancellationGuard` in `platform::cancellation` keyed by
  `(tenant_id, execution_id)`. Cancelling an Execution marks the store
  `Cancelled`, triggers all matching local tokens, publishes an immediate
  terminal `update` snapshot on `execution_bus`, and broadcasts on
  `af:exec:cancel` so peer instances and queue workers cancel in-flight work
  without relying on tight DB polling (a 2-second DB poll remains only as a
  reconnect safety net).
- **RAII `ApprovalGate` release**: `ApprovalGate::register` returns an RAII
  `ApprovalWaiter` that awaits `CANCEL_TOKEN` and removes its pending entry on
  drop or explicit `ApprovalGate::cancel`, preventing leaked `waiting_approval`
  state after cancellation.
- **Remote Executor and AI Runtime propagation**: `HttpExecutorClient` sends
  `DELETE /v1/executions/{id}` with `x-trigix-tenant-id`, races remote streams
  against `CANCEL_TOKEN`, and never falls back to `/v1/executions:run` after
  cancellation. Both the standalone Executor and AI Runtime (`DELETE
  /v1/executions/{id}`) actively cancel in-flight tasks and execute Agent tool
  `cleanup()` callbacks in a `finally` block so resources such as Browser
  Sessions are always released.

## Tenant isolation

Every Store query must continue binding `tenant_id`; callers must treat a record
owned by another Tenant as Not Found. Migration `0068_tenant_row_level_security`
adds PostgreSQL Row Level Security policies to every public table containing a
`tenant_id` column.

PostgreSQL integration tests verify that every tenant-bearing table has the
`tenant_isolation` policy after migrations run. Store and HTTP tests separately
verify that a Tenant cannot retrieve another Tenant's records.

Services that create tenant-bearing tables at runtime after the platform
migrations have completed must enable RLS and install the same
`tenant_isolation` policy as part of their idempotent schema initialization. The
AI Runtime's `af_kb_chunks`, `af_agent_session_summaries`,
`af_agent_session_memories`, `af_agent_long_term_memories`, and
`af_agent_skills` tables all follow this rule, setting `app.tenant_id` per
transaction and asserting RLS enablement and policy presence.

## Context engineering and layered Agent memory

The AI Runtime (`services/ai-runtime`) enforces bounded context windows,
deadlock guards, and tenant-isolated layered memory for Agent executions:

- **Token budgeting and two-stage compaction (`app/agent/context.py`)**:
  Individual tool outputs are bounded (`max_tool_output_chars`) preserving head
  and tail. Before each LLM turn, `compact_messages` estimates CJK-aware token
  usage against `max_context_tokens`, first folding older `tool_result` payloads
  outside the recent turn window while preserving valid `tool_use` /
  `tool_result` pairing, and then collapsing oldest intermediate turn pairs into
  a structured summary block when still over budget.
- **Deadlock and token circuit breakers**: `LoopGuard` blocks repeated identical
  tool invocations past `max_repeat_tool_calls` without re-executing side
  effects and halts deadlocked loops with `stop_reason: "loop_detected"`.
  Optional `max_total_tokens` (node config or `AGENT_MAX_TOTAL_TOKENS`) halts
  runaway runs with `stop_reason: "token_budget_exceeded"` and
  `_agent_truncated: true`.
- **Layered memory (`app/memory/`)**:
  - `SessionMemory` (`af_agent_session_memories` + `af_agent_session_summaries`)
    stores bounded ordered turns per `(tenant_id, session_id)`, rolling overflow
    into a concise session summary and injecting prior history when `session_id`
    is configured on an Agent Node.
  - `LongTermMemory` (`af_agent_long_term_memories`) stores pgvector-embedded
    facts/preferences keyed by `(tenant_id, namespace, key)` with hybrid vector
    and lexical retrieval, exposed via `/v1/memory/*`, automatic prompt recall
    (`<recalled_memory>`), and host-tenant-bound `memory_search` /
    `memory_write` Agent tools.

## Unified Tool governance, MCP Client, and Skill/Capability runtime

Agent tools across built-ins, custom nodes, MCP servers, and Skills share a
single `Tool` + `ToolPolicy` governance contract in `services/ai-runtime`:

- **Unified permission and approval enforcement (`ToolPolicy`)**: Every `Tool`
  carries `source`, `permissions`, and `requires_approval`. Before invoking any
  tool, `run_agent_loop` checks `denied_tools`, `allowed_permissions`, and
  `requires_approval` (failing closed unless `auto_approve_tools` is explicitly
  granted). `custom_node_tool` routes outbound calls through the same
  `_egress_send` SSRF and IP-pinning boundary as `http_request`.
- **Standard MCP Client (`app/mcp/client.py`)**: Discovers remote tools via
  JSON-RPC 2.0 `tools/list` and executes them via `tools/call` (supporting both
  JSON and Streamable HTTP SSE responses), enforcing default-deny egress /
  `mcp_allow_hosts`, per-server `tool_allowlist`, namespaced tool IDs
  (`mcp_<server>__<tool>`), and `ToolPolicy` permissions.
- **Runtime Capability/Skill registry (`app/skills/`)**: Aligned with
  `templates/capability/manifest.yaml`, `af_agent_skills` (RLS-enforced) stores
  immutable semantic versions per `(tenant_id, name)` with `/v1/skills/*`
  registration, activation, and deprecation APIs. Agent executions use
  two-level progressive disclosure: Level 1 injects a compact
  `<available_skills>` catalog without bloating the prompt, while Level 2
  exposes the tenant-bound `skill_load(name, version?)` tool (plus optional
  `active_skills` version pinning).

## AI Runtime service-to-service trust boundary and control-plane governance

- **Service-to-service Bearer authentication (`AI_RUNTIME_AUTH_TOKEN`)**:
  `services/ai-runtime/app/auth.py` enforces a pure-ASGI Bearer authentication
  middleware mirroring `BROWSER_RUNTIME_AUTH_TOKEN`. When
  `AI_RUNTIME_AUTH_TOKEN` is set, every route except `/healthz` requires a
  constant-time verified `Authorization: Bearer <token>` header; when
  `AI_RUNTIME_ENV=production` (or `TRIGIX_ENV=production`), a missing or weak
  (`< 32` characters) token fails closed both on startup (`validate_auth_config`)
  and per request (`503`). Both `services/executor` and `services/platform-rs`
  attach `AI_RUNTIME_AUTH_TOKEN` on all outbound calls to AI Runtime (Agent,
  RAG, cancellation, Skills, and Memory).
- **Authoritative host tenant binding**:
  - `services/executor` binds `Agent`, `Rag`, and `RagIngest` requests to the
    host execution tenant (`execution_core::current_tenant_id()` /
    `ExecutionContext::tenant_id`), ignoring any untrusted `tenant_id` in Node
    configuration JSON.
  - `services/platform-rs` proxies `/v1/skills/*` and `/v1/memory/*` through
    the authenticated control plane (`http/skills.rs`, `http/memory.rs`),
    deriving `tenant_id` exclusively from verified JWT `Claims`, enforcing
    `require_write` RBAC on mutations, and recording `AuditEvent`s in
    `Audit Log`.
  - **Tenant-scoped MCP Server Registry (`af_mcp_servers`, `/v1/mcp-servers`)**:
    Stores managed MCP endpoints, `tool_allowlist`, `permissions`,
    `requires_approval`, and a `Credential` reference (`credential_name`) under
    PostgreSQL RLS (`tenant_isolation`); URLs with embedded userinfo secrets
    are rejected. Agent Nodes reference managed servers via
    `mcp_server_refs: ["<slug>"]`, which `prepare_runtime_graph` expands
    transiently into `mcp_servers` (with `{{credential.<name>}}` header
    templates and `mcp_allow_hosts`) right before in-memory credential
    resolution, ensuring plaintext MCP secrets never enter stored Workflow
    Versions, `af_executions.graph_json`, Redis Streams, or API responses.

For the database policies to enforce isolation, production must connect through
a non-owner application role and set `app.tenant_id` for each transaction. Table
owners retain PostgreSQL's normal RLS bypass so schema migration remains
possible. Application filters and RLS are complementary controls, not substitutes.
