-- Durable suspension metadata for Approval and Wait nodes.
-- Workers persist completed node checkpoints in af_node_executions, transition
-- af_executions to waiting_approval with suspension metadata, and release their
-- task. External approval/resume events or the background timer runner claim
-- the transition atomically and re-dispatch from checkpoints.

ALTER TABLE af_executions ADD COLUMN IF NOT EXISTS suspended_node_id TEXT;
ALTER TABLE af_executions ADD COLUMN IF NOT EXISTS suspension_kind TEXT;
ALTER TABLE af_executions ADD COLUMN IF NOT EXISTS resume_at BIGINT;

CREATE INDEX IF NOT EXISTS idx_af_executions_due_resume
    ON af_executions (resume_at)
    WHERE status = 'waiting_approval' AND resume_at IS NOT NULL;
