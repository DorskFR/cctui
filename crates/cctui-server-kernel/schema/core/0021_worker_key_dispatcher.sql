-- The enrolled dispatcher running a worker key: the key authenticates only while
-- that dispatcher does. NULL for keys an older replica minted.
SET LOCAL lock_timeout = '10s';
ALTER TABLE public.auth_keys ADD COLUMN IF NOT EXISTS worker_dispatcher_id uuid;
