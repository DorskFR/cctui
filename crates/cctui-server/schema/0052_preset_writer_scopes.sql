-- The scopes a preset's runs may use, taken from the key that saved it.
-- NULL until a key saves it again, or a run backfills it from the recorded writer.
SET LOCAL lock_timeout = '10s';
ALTER TABLE presets ADD COLUMN IF NOT EXISTS writer_scopes text[];
