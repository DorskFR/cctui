-- Prompts an agent is blocked on, as the event that raised them.
CREATE TABLE IF NOT EXISTS open_prompts (
    session_id  TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    kind        TEXT NOT NULL CHECK (kind IN ('permission', 'question', 'plan')),
    request_id  TEXT NOT NULL DEFAULT '',
    event       JSONB NOT NULL,
    raised_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (session_id, kind, request_id)
);
