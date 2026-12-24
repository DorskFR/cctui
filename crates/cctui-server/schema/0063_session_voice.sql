-- The voice and playback speed one session speaks with, over its owner's own.
SET LOCAL lock_timeout = '10s';
ALTER TABLE session_overrides ADD COLUMN IF NOT EXISTS voice JSONB;
