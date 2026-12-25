-- What a tool output the storage lifecycle shortened was before: a daemon that
-- sends the full output again must not bring it back as a new event.
SET LOCAL lock_timeout = '10s';
CREATE TABLE IF NOT EXISTS storage_lifecycle_originals (
    event_id     BIGINT PRIMARY KEY REFERENCES stream_events(id) ON DELETE CASCADE,
    session_id   TEXT NOT NULL,
    content_hash BYTEA NOT NULL
);
CREATE INDEX IF NOT EXISTS storage_lifecycle_originals_hash_idx
    ON storage_lifecycle_originals (session_id, content_hash);
