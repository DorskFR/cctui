-- The unreferenced-blob sweep pages daemon_blobs in (created_at, hash) order
-- from a keyset cursor; without this index every page sorts the whole table.
--
-- Built here only while the table is small. A populated table takes a full
-- heap pass that would hold its writes, so it is built out of band with
-- CREATE INDEX CONCURRENTLY under the same name (index_backfill).
SET LOCAL lock_timeout = '10s';
DO $$
BEGIN
    IF (SELECT count(*) FROM (SELECT 1 FROM public.daemon_blobs LIMIT 20001) s) <= 20000 THEN
        CREATE INDEX IF NOT EXISTS idx_daemon_blobs_created_at_hash
            ON public.daemon_blobs (created_at, hash);
    END IF;
END
$$;
