-- What a key of kind 'client' is bound to. Such a key without its row here
-- authenticates nothing, so deleting the profile or the machine ends it.
SET LOCAL lock_timeout = '10s';
CREATE TABLE IF NOT EXISTS client_keys (
    key_id      UUID PRIMARY KEY REFERENCES auth_keys (id) ON DELETE CASCADE,
    profile_id  UUID NOT NULL REFERENCES session_profiles (id) ON DELETE CASCADE,
    machine_id  UUID NOT NULL REFERENCES machines (id) ON DELETE CASCADE,
    working_dir TEXT NOT NULL CHECK (working_dir LIKE '/_%')
);
CREATE INDEX IF NOT EXISTS client_keys_profile_idx ON client_keys (profile_id);
CREATE INDEX IF NOT EXISTS client_keys_machine_idx ON client_keys (machine_id);

-- The sessions a client key may see and drive. Written before the launch leaves
-- the server, so there is no foreign key to sessions: the row is not there yet.
-- Keyed by launch key until the session registers, and by session id after.
CREATE TABLE IF NOT EXISTS client_sessions (
    session_id TEXT PRIMARY KEY,
    key_id     UUID NOT NULL REFERENCES auth_keys (id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS client_sessions_key_idx ON client_sessions (key_id);
