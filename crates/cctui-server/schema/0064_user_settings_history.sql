-- What a user's settings were before each change.
SET LOCAL lock_timeout = '10s';
CREATE TABLE IF NOT EXISTS user_settings_history (
    id          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    user_id     UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    version     INTEGER NOT NULL,
    data        JSONB NOT NULL,
    saved_at    TIMESTAMPTZ NOT NULL,
    replaced_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS user_settings_history_user_idx
    ON user_settings_history (user_id, replaced_at DESC, id DESC);
