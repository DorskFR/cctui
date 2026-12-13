-- A worker key ends in the same transaction as the key that minted it or the
-- dispatcher running it, whichever code path (or server version) ends them.
SET LOCAL lock_timeout = '10s';

UPDATE public.auth_keys k
SET worker_dispatcher_id = d.dispatcher_id
FROM public.dispatch_identities d
WHERE k.kind = 'ephemeral' AND k.worker_dispatcher_id IS NULL
  AND k.key_hash = d.machine_key_hash;

CREATE OR REPLACE FUNCTION public.end_bound_worker_keys() RETURNS trigger
    LANGUAGE plpgsql AS $$
BEGIN
    IF TG_TABLE_NAME = 'auth_keys' THEN
        UPDATE public.auth_keys w SET revoked_at = now()
        WHERE w.kind = 'ephemeral' AND w.revoked_at IS NULL
          AND (w.issuer_key_id = OLD.id
               OR w.worker_dispatcher_id IN (
                   SELECT d.id FROM public.dispatchers d WHERE d.key_hash = OLD.key_hash));
    ELSE
        UPDATE public.auth_keys w SET revoked_at = now()
        WHERE w.kind = 'ephemeral' AND w.revoked_at IS NULL AND w.worker_dispatcher_id = OLD.id;
    END IF;
    RETURN NULL;
END
$$;

DROP TRIGGER IF EXISTS auth_keys_end_bound_workers ON public.auth_keys;
CREATE TRIGGER auth_keys_end_bound_workers AFTER UPDATE OF revoked_at ON public.auth_keys
    FOR EACH ROW
    WHEN (OLD.revoked_at IS NULL AND NEW.revoked_at IS NOT NULL AND OLD.kind <> 'ephemeral')
    EXECUTE FUNCTION public.end_bound_worker_keys();

DROP TRIGGER IF EXISTS auth_keys_end_bound_workers_on_delete ON public.auth_keys;
CREATE TRIGGER auth_keys_end_bound_workers_on_delete AFTER DELETE ON public.auth_keys
    FOR EACH ROW WHEN (OLD.kind <> 'ephemeral' AND OLD.revoked_at IS NULL)
    EXECUTE FUNCTION public.end_bound_worker_keys();

DROP TRIGGER IF EXISTS dispatchers_end_bound_workers ON public.dispatchers;
CREATE TRIGGER dispatchers_end_bound_workers AFTER UPDATE OF revoked_at, deleted_at
    ON public.dispatchers
    FOR EACH ROW
    WHEN ((OLD.revoked_at IS NULL AND NEW.revoked_at IS NOT NULL)
          OR (OLD.deleted_at IS NULL AND NEW.deleted_at IS NOT NULL))
    EXECUTE FUNCTION public.end_bound_worker_keys();

DROP TRIGGER IF EXISTS dispatchers_end_bound_workers_on_delete ON public.dispatchers;
CREATE TRIGGER dispatchers_end_bound_workers_on_delete AFTER DELETE ON public.dispatchers
    FOR EACH ROW EXECUTE FUNCTION public.end_bound_worker_keys();
