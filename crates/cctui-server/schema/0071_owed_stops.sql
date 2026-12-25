-- Sessions a person archived whose machine has not been told to stop them yet.
SET LOCAL lock_timeout = '10s';
CREATE TABLE IF NOT EXISTS owed_stops (
    session_id  TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    -- The archive it belongs to: a later one owes its own.
    archived_at TIMESTAMPTZ NOT NULL,
    noted_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- Since when its machine is heard from again.
    reachable_since TIMESTAMPTZ
);
