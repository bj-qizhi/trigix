// Copyright © 2026 北京祺智科技有限公司. All rights reserved.
// https://www.qzso.com/ · managecode@gmail.com

//! Process-local and cross-instance cooperative cancellation registry for active
//! workflow executions.
//!
//! Every running execution (inline, HTTP, or queue worker) registers a
//! [`CancellationGuard`] for `(tenant_id, execution_id)` and scopes its
//! [`execution_core::CancellationToken`] onto the execution task. Calling
//! [`publish_cancel`] cancels all local tokens immediately and fans out to
//! other instances via the Redis Pub/Sub bridge when configured.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use execution_core::CancellationToken;

type EntryList = Vec<(u64, CancellationToken)>;

static REGISTRY: LazyLock<Mutex<HashMap<String, EntryList>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

type RemoteCancelPublisher = Arc<dyn Fn(&str, &str) + Send + Sync>;
static REMOTE_PUBLISHER: OnceLock<RemoteCancelPublisher> = OnceLock::new();

fn key(tenant_id: &str, execution_id: &str) -> String {
    format!("{tenant_id}\u{1f}{execution_id}")
}

/// RAII registration handle for one active execution's cancellation token.
/// Dropping the guard removes this specific registration from the registry so
/// entries never leak after completion or abort.
pub struct CancellationGuard {
    key: String,
    id: u64,
    token: CancellationToken,
}

impl CancellationGuard {
    pub fn token(&self) -> CancellationToken {
        self.token.clone()
    }
}

impl Drop for CancellationGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = REGISTRY.lock() {
            if let Some(entries) = map.get_mut(&self.key) {
                entries.retain(|(id, _)| *id != self.id);
                if entries.is_empty() {
                    map.remove(&self.key);
                }
            }
        }
    }
}

/// Register an active execution and obtain its RAII cancellation guard.
pub fn register(tenant_id: &str, execution_id: &str) -> CancellationGuard {
    let reg_key = key(tenant_id, execution_id);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let token = CancellationToken::new();
    if let Ok(mut map) = REGISTRY.lock() {
        map.entry(reg_key.clone())
            .or_default()
            .push((id, token.clone()));
    }
    CancellationGuard {
        key: reg_key,
        id,
        token,
    }
}

/// Install the cross-instance Redis Pub/Sub fan-out hook (idempotent — first wins).
pub fn set_remote_publisher(publisher: RemoteCancelPublisher) {
    let _ = REMOTE_PUBLISHER.set(publisher);
}

/// Returns true when a cross-instance cancellation publisher has been installed.
pub fn has_remote_publisher() -> bool {
    REMOTE_PUBLISHER.get().is_some()
}

/// Cancel all active local tokens for `(tenant_id, execution_id)`.
/// Returns `true` if at least one active token was signalled.
pub fn cancel_local(tenant_id: &str, execution_id: &str) -> bool {
    let tokens: Vec<CancellationToken> = REGISTRY
        .lock()
        .ok()
        .and_then(|map| {
            map.get(&key(tenant_id, execution_id))
                .map(|entries| entries.iter().map(|(_, t)| t.clone()).collect())
        })
        .unwrap_or_default();
    let any = !tokens.is_empty();
    for token in tokens {
        token.cancel();
    }
    any
}

/// Cancel local tokens immediately and fan out to peer instances via Redis
/// Pub/Sub when a remote publisher is installed.
pub fn publish_cancel(tenant_id: &str, execution_id: &str) -> bool {
    let cancelled_local = cancel_local(tenant_id, execution_id);
    if let Some(remote) = REMOTE_PUBLISHER.get() {
        remote(tenant_id, execution_id);
    }
    cancelled_local
}

/// Deliver a cancellation signal received from a peer instance via Redis
/// Pub/Sub. Local delivery only — never re-broadcasts, preventing echo loops.
pub fn deliver_from_remote(tenant_id: &str, execution_id: &str) -> bool {
    cancel_local(tenant_id, execution_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_and_cancel_local_signals_token_and_drop_cleans_up() {
        let guard = register("tenant-c1", "exec-c1");
        let token = guard.token();
        assert!(!token.is_cancelled());

        assert!(cancel_local("tenant-c1", "exec-c1"));
        assert!(token.is_cancelled());

        drop(guard);
        assert!(!cancel_local("tenant-c1", "exec-c1"));
    }

    #[test]
    fn cancellation_is_tenant_isolated() {
        let guard_a = register("tenant-a", "shared-exec");
        let guard_b = register("tenant-b", "shared-exec");

        assert!(cancel_local("tenant-a", "shared-exec"));
        assert!(guard_a.token().is_cancelled());
        assert!(!guard_b.token().is_cancelled());
    }

    #[test]
    fn multiple_registrations_for_same_execution_all_cancel() {
        let g1 = register("tenant-m", "exec-m");
        let g2 = register("tenant-m", "exec-m");

        assert!(deliver_from_remote("tenant-m", "exec-m"));
        assert!(g1.token().is_cancelled());
        assert!(g2.token().is_cancelled());
    }
}
