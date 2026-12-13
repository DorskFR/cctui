-- The key that last wrote a preset: its runs dispatch within that key's grant.
-- NULL for presets written before it was recorded or by a legacy credential.
SET LOCAL lock_timeout = '10s';
ALTER TABLE presets ADD COLUMN IF NOT EXISTS writer_key_id uuid;
