-- When the session was last archived; NULL while it is not archived. Kept by a
-- trigger because several writers flip `status` to and from 'archived'.
SET LOCAL lock_timeout = '10s';
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS archived_at TIMESTAMPTZ;

CREATE OR REPLACE FUNCTION public.sessions_archived_at() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF NEW.status = 'archived' THEN
        IF TG_OP = 'INSERT' OR OLD.status IS DISTINCT FROM 'archived' THEN
            NEW.archived_at := COALESCE(NEW.archived_at, now());
        END IF;
    ELSE
        NEW.archived_at := NULL;
    END IF;
    RETURN NEW;
END
$$;

CREATE OR REPLACE TRIGGER sessions_archived_at
    BEFORE INSERT OR UPDATE OF status ON public.sessions
    FOR EACH ROW EXECUTE FUNCTION public.sessions_archived_at();

UPDATE sessions s
   SET archived_at = e.at
  FROM (SELECT id, max(occurred_at) AS at
          FROM (SELECT session_id AS id, occurred_at
                  FROM events
                 WHERE kind = 'session.archived' AND session_id IS NOT NULL
                UNION ALL
                SELECT d.id, ev.occurred_at
                  FROM events ev,
                       jsonb_array_elements_text(
                           CASE WHEN jsonb_typeof(ev.detail -> 'descendants') = 'array'
                                THEN ev.detail -> 'descendants' ELSE '[]'::jsonb END) AS d(id)
                 WHERE ev.kind = 'session.archived') archives
         GROUP BY id) e
 WHERE s.id = e.id AND s.status = 'archived' AND s.archived_at IS NULL;
