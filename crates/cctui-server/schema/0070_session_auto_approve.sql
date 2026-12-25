-- A person has cctui answer this session's tool permission prompts with yes.
SET LOCAL lock_timeout = '10s';
ALTER TABLE session_overrides
    ADD COLUMN IF NOT EXISTS auto_approve BOOLEAN NOT NULL DEFAULT false;
