-- The loans of apps that run, for a server that starts anew. A row is written when
-- the app has heard of its loan and goes with it; `ended_loans` counts before it.
-- What the person said is never in here.
SET LOCAL lock_timeout = '10s';
CREATE TABLE IF NOT EXISTS open_loans (
    machine_id  uuid        NOT NULL REFERENCES machines (id) ON DELETE CASCADE,
    app         text        NOT NULL,
    loan        uuid        NOT NULL UNIQUE,
    user_id     uuid        NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    session_id  text        NOT NULL REFERENCES sessions (id) ON DELETE CASCADE,
    -- The app's own key: without it nobody can ask for the loan any more.
    key_id      uuid        NOT NULL REFERENCES auth_keys (id) ON DELETE CASCADE,
    name        text        NOT NULL,
    -- Proves to the app who calls it. Sealed with the vault key; without one no row is written.
    ticket      text        NOT NULL,
    -- The person's last sign of life in the session: 24 hours after it the loan is over.
    spoken_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (machine_id, app)
);
CREATE INDEX IF NOT EXISTS open_loans_user_idx ON open_loans (user_id);
CREATE INDEX IF NOT EXISTS open_loans_session_idx ON open_loans (session_id);
CREATE INDEX IF NOT EXISTS open_loans_key_idx ON open_loans (key_id);
