-- The working directory a spawn launched in, so the gateway tool guard knows
-- it before the session row is registered.
ALTER TABLE public.session_tokens ADD COLUMN IF NOT EXISTS spawn_working_dir text;
