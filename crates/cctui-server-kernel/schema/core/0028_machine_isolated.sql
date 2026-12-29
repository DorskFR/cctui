-- NULL is off, as for every machine that was there before.
ALTER TABLE machines ADD COLUMN IF NOT EXISTS isolated boolean;
