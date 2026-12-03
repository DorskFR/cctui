-- A follow-up whose machine is offline waits as a queued spawn and launches
-- when the daemon is back; it holds its source like a pending one.
ALTER TABLE session_followup_ops DROP CONSTRAINT IF EXISTS session_followup_ops_state_check;
ALTER TABLE session_followup_ops ADD CONSTRAINT session_followup_ops_state_check
    CHECK (state IN ('pending', 'queued', 'registered', 'failed'));

ALTER TABLE session_followup_ops ADD COLUMN IF NOT EXISTS queued_session_id TEXT;
ALTER TABLE session_followup_ops ADD COLUMN IF NOT EXISTS dispatched_at TIMESTAMPTZ;

DROP INDEX IF EXISTS session_followup_ops_one_pending;
CREATE UNIQUE INDEX session_followup_ops_one_pending
    ON session_followup_ops (source_session_id) WHERE state IN ('pending', 'queued');

CREATE INDEX IF NOT EXISTS session_followup_ops_queued
    ON session_followup_ops (queued_session_id) WHERE queued_session_id IS NOT NULL;
