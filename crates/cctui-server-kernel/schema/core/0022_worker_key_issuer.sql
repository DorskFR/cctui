-- The key that minted a worker key: the worker key authenticates only while
-- that key does. NULL for server-issued worker keys and for rows an older
-- replica minted.
SET LOCAL lock_timeout = '10s';
ALTER TABLE public.auth_keys ADD COLUMN IF NOT EXISTS issuer_key_id uuid;
