-- The blob upload quota and the unreferenced-blob sweep look blobs up by hash
-- in the tables that reference them; session_blob_links' key leads with
-- session_id, so neither lookup could use an index.
--
-- Built here only while the table is small. A populated table takes a full
-- heap pass that would hold its writes, so it is built out of band with
-- CREATE INDEX CONCURRENTLY under the same names (index_backfill).
SET LOCAL lock_timeout = '10s';
DO $$
BEGIN
    IF (SELECT count(*) FROM (SELECT 1 FROM public.session_blob_links LIMIT 20001) s) <= 20000 THEN
        CREATE INDEX IF NOT EXISTS idx_session_blob_links_hash
            ON public.session_blob_links (hash);
    END IF;
    IF (SELECT count(*) FROM (SELECT 1 FROM public.session_attachments LIMIT 20001) s) <= 20000 THEN
        CREATE INDEX IF NOT EXISTS idx_session_attachments_hash
            ON public.session_attachments (hash);
    END IF;
END
$$;
