-- What a device login's approver authorized: the key that approved it and the
-- scopes it held. NULL on rows an older replica approved.
SET LOCAL lock_timeout = '10s';
ALTER TABLE public.device_auth_requests
    ADD COLUMN IF NOT EXISTS approver_key_id uuid,
    ADD COLUMN IF NOT EXISTS approved_scopes text[];
