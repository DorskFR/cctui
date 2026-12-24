-- A marked rule goes into a launch before the others.
SET LOCAL lock_timeout = '10s';
ALTER TABLE context_items
    ADD COLUMN IF NOT EXISTS must_deliver BOOLEAN NOT NULL DEFAULT false;

-- The rules that matched the latest launch but did not fit.
ALTER TABLE session_context
    ADD COLUMN IF NOT EXISTS dropped JSONB NOT NULL DEFAULT '[]';
