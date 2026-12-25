-- Rooms a session is in. `sessions.room_id` stays the first of them: it is what
-- lists group by, and what a server of the previous version reads and writes.
SET LOCAL lock_timeout = '10s';
CREATE TABLE IF NOT EXISTS session_rooms (
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    room_id    UUID NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    joined_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (session_id, room_id)
);
CREATE INDEX IF NOT EXISTS session_rooms_room_idx ON session_rooms (room_id);

INSERT INTO session_rooms (session_id, room_id)
SELECT id, room_id FROM sessions WHERE room_id IS NOT NULL
ON CONFLICT DO NOTHING;

CREATE OR REPLACE FUNCTION public.session_rooms_follow() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND OLD.room_id IS DISTINCT FROM NEW.room_id THEN
        DELETE FROM session_rooms WHERE session_id = NEW.id AND room_id = OLD.room_id;
    END IF;
    IF NEW.room_id IS NOT NULL THEN
        INSERT INTO session_rooms (session_id, room_id) VALUES (NEW.id, NEW.room_id)
        ON CONFLICT DO NOTHING;
    END IF;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE TRIGGER session_rooms_follow
    AFTER INSERT OR UPDATE OF room_id ON public.sessions
    FOR EACH ROW EXECUTE FUNCTION public.session_rooms_follow();
