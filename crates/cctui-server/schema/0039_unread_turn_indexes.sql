-- The unread count reads only the message rows that end or bound a turn: a
-- non-empty, non-meta assistant reply, and a user line or turn_duration
-- annotation. These partial indexes hold exactly those rows, so the count is an
-- index-only walk that never reads payloads. The predicates must stay
-- character-identical to the branches of the unread statement.
--
-- The visibility map has to stay current for index-only scans: insert-driven
-- vacuums run after 1% new rows instead of 20%.
ALTER TABLE public.stream_events SET (autovacuum_vacuum_insert_scale_factor = 0.01);

-- Built here only while the table is small. A populated table takes a full
-- heap and TOAST pass that would hold its writes, so it is built out of band
-- with CREATE INDEX CONCURRENTLY under the same names; the unread count uses
-- them once both are valid.
SET LOCAL lock_timeout = '10s';
DO $$
BEGIN
    IF (SELECT count(*) FROM (SELECT 1 FROM public.stream_events LIMIT 20001) s) <= 20000 THEN
        CREATE INDEX IF NOT EXISTS idx_stream_events_unread_reply
            ON public.stream_events (session_id, created_at DESC, id DESC)
            WHERE event_type = 'message'
              AND payload->>'role' = 'assistant'
              AND (payload->'meta') IS DISTINCT FROM 'true'::jsonb
              AND btrim(COALESCE(payload->>'text', payload->>'content', '')) <> '';
        CREATE INDEX IF NOT EXISTS idx_stream_events_unread_boundary
            ON public.stream_events (session_id, created_at DESC, id DESC)
            WHERE event_type = 'message'
              AND (payload->>'role' = 'user'
                   OR (payload->>'role' = 'turn_annotation'
                       AND payload->>'annotation' = 'turn_duration'));
    END IF;
END
$$;
