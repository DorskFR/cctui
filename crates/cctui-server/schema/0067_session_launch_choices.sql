-- What a launch chose that its session does not show: to run on the machine's
-- own login, and a Codex speed. Its follow-ups are launched the same way.
SET LOCAL lock_timeout = '10s';
ALTER TABLE session_overrides
    ADD COLUMN IF NOT EXISTS own_login BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS service_tier TEXT;
