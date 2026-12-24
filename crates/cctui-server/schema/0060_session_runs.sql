-- What a launch preset started a session for. The row waits under the launch
-- key until the session registers.
SET LOCAL lock_timeout = '10s';
CREATE TABLE IF NOT EXISTS session_runs (
    spawn_key   TEXT PRIMARY KEY,
    session_id  TEXT UNIQUE REFERENCES sessions(id) ON DELETE CASCADE,
    preset_id   UUID,
    preset_name TEXT NOT NULL DEFAULT '',
    trigger     TEXT NOT NULL CHECK (trigger IN ('cron', 'inbox', 'chain', 'run_now')),
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- A child belongs to the run of its parent. A follow-up does not: a person may
-- have asked for it, and one a preset starts has a row of its own.
CREATE OR REPLACE FUNCTION public.session_runs_inherit() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    INSERT INTO session_runs (spawn_key, session_id, preset_id, preset_name, trigger)
    SELECT 'child:' || NEW.id, NEW.id, r.preset_id, r.preset_name, r.trigger
      FROM session_runs r
     WHERE r.session_id = NEW.parent_id
       AND COALESCE(NEW.metadata ->> 'relation', '') NOT IN ('followup', 'fork', 'detached')
    ON CONFLICT DO NOTHING;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER session_runs_inherit
    AFTER INSERT OR UPDATE OF parent_id ON public.sessions
    FOR EACH ROW WHEN (NEW.parent_id IS NOT NULL)
    EXECUTE FUNCTION public.session_runs_inherit();

-- Runs still in the inbox name their preset.
INSERT INTO session_runs (spawn_key, session_id, preset_id, preset_name, trigger, created_at)
SELECT DISTINCT ON (s.id)
       'past:' || s.id, s.id, l.preset_id, COALESCE(p.name, ''),
       CASE WHEN e.source <> 'schedule' THEN
                 CASE WHEN e.source = 'outcome' THEN 'chain' ELSE 'inbox' END
            WHEN e.payload ->> 'manual' = 'true' THEN 'run_now'
            ELSE 'cron' END,
       s.registered_at
  FROM inbox_events e
  JOIN inbox_lanes l ON l.id = e.lane_id AND l.preset_id IS NOT NULL
  JOIN sessions s ON s.id = e.delivered_session_id
  LEFT JOIN presets p ON p.id = l.preset_id
 WHERE e.delivered_as IN ('spawn', 'dispatch', 'followup')
 ORDER BY s.id, e.seq
ON CONFLICT DO NOTHING;

-- Older ones are known by the marker in their first prompt only.
INSERT INTO session_runs (spawn_key, session_id, trigger, created_at)
SELECT 'past:' || s.id, s.id, 'inbox', s.registered_at
  FROM sessions s
  JOIN LATERAL (
       SELECT COALESCE(e.payload ->> 'text', e.payload ->> 'content') AS text
         FROM stream_events e
        WHERE e.session_id = s.id AND e.event_type = 'message' AND e.payload ->> 'role' = 'user'
        ORDER BY e.id LIMIT 1) first ON true
 WHERE first.text ~ '(^|\n)\[cctui inbox: [0-9]+ events?\]'
ON CONFLICT DO NOTHING;

INSERT INTO session_runs (spawn_key, session_id, preset_id, preset_name, trigger, created_at)
WITH RECURSIVE nested AS (
    SELECT s.id, r.preset_id, r.preset_name, r.trigger, s.registered_at, 1 AS depth
      FROM session_runs r JOIN sessions s ON s.parent_id = r.session_id
     WHERE COALESCE(s.metadata ->> 'relation', '') NOT IN ('followup', 'fork', 'detached')
    UNION ALL
    SELECT s.id, n.preset_id, n.preset_name, n.trigger, s.registered_at, n.depth + 1
      FROM nested n JOIN sessions s ON s.parent_id = n.id
     WHERE COALESCE(s.metadata ->> 'relation', '') NOT IN ('followup', 'fork', 'detached')
       AND n.depth < 20)
SELECT 'child:' || id, id, preset_id, preset_name, trigger, registered_at FROM nested
ON CONFLICT DO NOTHING;
