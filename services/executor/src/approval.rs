// Copyright © 2026 北京祺智科技有限公司. All rights reserved.
// https://www.qzso.com/ · managecode@gmail.com

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::oneshot;

#[derive(Debug, PartialEq, Eq)]
pub enum ApprovalError {
    NotFound,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ApprovalWaitOutcome {
    Approved,
    Rejected,
    Cancelled,
}

struct GateEntry {
    seq: u64,
    tx: oneshot::Sender<bool>,
}

#[derive(Clone, Default)]
pub struct ApprovalGate {
    pending: Arc<Mutex<HashMap<String, GateEntry>>>,
    next_seq: Arc<AtomicU64>,
}

/// RAII handle returned by [`ApprovalGate::register`]. Dropping it (for example
/// when the enclosing execution future is cancelled or aborted) synchronously
/// removes the pending entry from [`ApprovalGate`] so `is_waiting` never leaks.
pub struct ApprovalWaiter {
    gate: ApprovalGate,
    execution_id: String,
    seq: u64,
    rx: oneshot::Receiver<bool>,
}

impl ApprovalWaiter {
    /// Wait until an approver resolves the gate, the gate is explicitly
    /// cancelled, or the active execution's `CancellationToken` fires.
    pub async fn wait(mut self) -> ApprovalWaitOutcome {
        let cancel_token = execution_core::current_cancel_token();
        match cancel_token {
            Some(token) => {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => ApprovalWaitOutcome::Cancelled,
                    res = &mut self.rx => match res {
                        Ok(true) => ApprovalWaitOutcome::Approved,
                        Ok(false) => ApprovalWaitOutcome::Rejected,
                        Err(_) => ApprovalWaitOutcome::Cancelled,
                    },
                }
            }
            None => match (&mut self.rx).await {
                Ok(true) => ApprovalWaitOutcome::Approved,
                Ok(false) => ApprovalWaitOutcome::Rejected,
                Err(_) => ApprovalWaitOutcome::Cancelled,
            },
        }
    }
}

impl Drop for ApprovalWaiter {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.gate.pending.lock() {
            if pending
                .get(&self.execution_id)
                .is_some_and(|entry| entry.seq == self.seq)
            {
                pending.remove(&self.execution_id);
            }
        }
    }
}

impl ApprovalGate {
    pub async fn register(&self, execution_id: String) -> ApprovalWaiter {
        let (tx, rx) = oneshot::channel();
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(execution_id.clone(), GateEntry { seq, tx });
        }
        ApprovalWaiter {
            gate: self.clone(),
            execution_id,
            seq,
            rx,
        }
    }

    pub async fn resolve(&self, execution_id: &str, approved: bool) -> Result<(), ApprovalError> {
        let entry = self
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(execution_id))
            .ok_or(ApprovalError::NotFound)?;
        // If receiver was dropped (execution already ended), treat as ok
        let _ = entry.tx.send(approved);
        Ok(())
    }

    /// Release any pending approval/resume waiter for `execution_id` without
    /// approving or rejecting it. Returns `true` if a waiter was removed.
    pub fn cancel(&self, execution_id: &str) -> bool {
        self.pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(execution_id))
            .is_some()
    }

    pub async fn is_waiting(&self, execution_id: &str) -> bool {
        self.pending
            .lock()
            .map(|pending| pending.contains_key(execution_id))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dropping_waiter_clears_waiting_state() {
        let gate = ApprovalGate::default();
        let waiter = gate.register("exec-1".to_string()).await;
        assert!(gate.is_waiting("exec-1").await);

        drop(waiter);
        assert!(!gate.is_waiting("exec-1").await);
        assert_eq!(
            gate.resolve("exec-1", true).await,
            Err(ApprovalError::NotFound)
        );
    }

    #[tokio::test]
    async fn cancel_releases_waiter_and_clears_waiting_state() {
        let gate = ApprovalGate::default();
        let waiter = gate.register("exec-2".to_string()).await;
        assert!(gate.is_waiting("exec-2").await);

        assert!(gate.cancel("exec-2"));
        assert!(!gate.is_waiting("exec-2").await);
        assert_eq!(waiter.wait().await, ApprovalWaitOutcome::Cancelled);
        assert!(!gate.cancel("exec-2"));
    }

    #[tokio::test]
    async fn cancellation_token_unblocks_waiter_and_clears_gate() {
        let gate = ApprovalGate::default();
        let token = execution_core::CancellationToken::new();
        let cancel = token.clone();
        let gate_clone = gate.clone();

        let task = tokio::spawn(execution_core::CANCEL_TOKEN.scope(Some(token), async move {
            let waiter = gate_clone.register("exec-3".to_string()).await;
            waiter.wait().await
        }));

        while !gate.is_waiting("exec-3").await {
            tokio::task::yield_now().await;
        }
        cancel.cancel();

        assert_eq!(task.await.unwrap(), ApprovalWaitOutcome::Cancelled);
        assert!(!gate.is_waiting("exec-3").await);
    }

    #[tokio::test]
    async fn stale_waiter_drop_does_not_clobber_newer_registration() {
        let gate = ApprovalGate::default();
        let first = gate.register("exec-4".to_string()).await;
        let second = gate.register("exec-4".to_string()).await;

        drop(first);
        assert!(gate.is_waiting("exec-4").await);
        gate.resolve("exec-4", true).await.unwrap();
        assert_eq!(second.wait().await, ApprovalWaitOutcome::Approved);
        assert!(!gate.is_waiting("exec-4").await);
    }
}
