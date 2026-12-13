-- A dispatch machine holds no credential: workers bring their own key.
SET LOCAL lock_timeout = '10s';
UPDATE public.machines
SET dispatch_key = NULL, key_hash = 'retired:' || id::text
WHERE kind = 'dispatch' AND (dispatch_key IS NOT NULL OR key_hash NOT LIKE 'retired:%');
