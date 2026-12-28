ALTER TABLE session_viewers ADD COLUMN IF NOT EXISTS attended boolean NOT NULL DEFAULT true;
