-- Messages of agents and automations to a session whose prompt cache has
-- expired: kept until a person decides, or talks to the session.
SET LOCAL lock_timeout = '10s';
CREATE TABLE IF NOT EXISTS cold_holds (
    id                UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id           UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    target_session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    sender_session_id TEXT NOT NULL DEFAULT '',
    source            TEXT NOT NULL,
    body              TEXT NOT NULL,
    digest            TEXT NOT NULL,
    -- False for a notice nobody needs to decide on.
    ask               BOOLEAN NOT NULL DEFAULT true,
    -- `acting` while a decision is carried out; a sweep takes back what a dead
    -- server left there.
    state             TEXT NOT NULL DEFAULT 'held'
        CHECK (state IN ('held', 'acting', 'delivered', 'followup', 'folded', 'dropped')),
    -- One more each time the owner is asked anew.
    round             INTEGER NOT NULL DEFAULT 0,
    idle_secs         BIGINT NOT NULL,
    ttl_secs          BIGINT NOT NULL,
    est_tokens        BIGINT NOT NULL,
    est_usd           DOUBLE PRECISION NOT NULL DEFAULT 0,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    settled_at        TIMESTAMPTZ
);
CREATE UNIQUE INDEX IF NOT EXISTS cold_holds_open_idx
    ON cold_holds (target_session_id, sender_session_id, digest)
    WHERE state IN ('held', 'acting');

-- Sessions whose account turned the one-hour prompt cache off.
CREATE TABLE IF NOT EXISTS session_short_cache (
    session_id TEXT PRIMARY KEY,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- The room a child joins once it registers, by its launch key.
CREATE TABLE IF NOT EXISTS session_room_intents (
    spawn_key  TEXT PRIMARY KEY,
    room_id    UUID NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- An inbox batch that waits in cold_holds instead of starting a turn.
ALTER TABLE inbox_events DROP CONSTRAINT IF EXISTS inbox_events_delivered_as_check;
ALTER TABLE inbox_events ADD CONSTRAINT inbox_events_delivered_as_check
    CHECK (delivered_as IN ('reply', 'spawn', 'followup', 'dispatch', 'held_cold'));
