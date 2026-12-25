SET LOCAL lock_timeout = '10s';

-- A follow-up launched from the spawn dialog archives the session it continues.
ALTER TABLE session_followup_intents
    ADD COLUMN IF NOT EXISTS archive_source BOOLEAN NOT NULL DEFAULT false;

-- Spoken messages that wait for a follow-up to start, or go back when it fails.
CREATE TABLE IF NOT EXISTS voice_handovers (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    session_id  TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    followup_id UUID,
    content     TEXT NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- Until then one looker is sending it.
    leased_until TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS voice_handovers_created_idx ON voice_handovers (created_at);

-- Launch keys of the sessions that start detached from the one that asked.
CREATE TABLE IF NOT EXISTS session_detach_intents (
    spawn_key  TEXT PRIMARY KEY,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
