-- A dispatch machine holds no credential of its own: only its workers'
-- session-bound keys may authenticate on it.
SET LOCAL lock_timeout = '10s';
UPDATE public.auth_keys k
SET revoked_at = now()
FROM public.machines m
WHERE m.id = k.machine_id AND m.kind = 'dispatch'
  AND k.kind <> 'ephemeral' AND k.revoked_at IS NULL;
