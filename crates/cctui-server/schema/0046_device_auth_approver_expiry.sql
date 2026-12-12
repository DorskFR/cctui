-- When the key that approved a device login stops working: the device's key
-- never outlives it. NULL for an approver that never expires, and for rows an
-- older replica writes.
SET LOCAL lock_timeout = '10s';
ALTER TABLE public.device_auth_requests ADD COLUMN IF NOT EXISTS approver_expires_at timestamptz;
