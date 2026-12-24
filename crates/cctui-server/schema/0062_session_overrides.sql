-- Settings that differ from the account's: a profile's auto mode rules, and
-- what one session was told to do otherwise.
SET LOCAL lock_timeout = '10s';
ALTER TABLE session_profiles ADD COLUMN IF NOT EXISTS auto_mode JSONB;

-- Keyed by launch key until the session registers, and by session id after.
CREATE TABLE IF NOT EXISTS session_overrides (
    session_key     TEXT PRIMARY KEY,
    auto_mode       JSONB,
    allow_worktrees BOOLEAN NOT NULL DEFAULT false,
    skip_rules      BOOLEAN NOT NULL DEFAULT false,
    -- May answer its children's permission prompts. Not in sessions.metadata,
    -- which a machine's key can write.
    answers_children BOOLEAN NOT NULL DEFAULT false,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
