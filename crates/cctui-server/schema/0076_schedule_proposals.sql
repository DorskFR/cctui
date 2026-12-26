-- A change to a person's schedules that a session asks for. It belongs to an
-- item of the "needs you" list and does nothing until that item is approved.
CREATE TABLE IF NOT EXISTS schedule_proposals (
    action_id    UUID PRIMARY KEY REFERENCES session_user_actions (id) ON DELETE CASCADE,
    session_id   TEXT NOT NULL,
    user_id      UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    change       JSONB NOT NULL,
    -- The answer on its way to the session, and whether it is a plain "Approve".
    answer_event UUID UNIQUE,
    approved     BOOLEAN NOT NULL DEFAULT false,
    -- Set by the one delivery that applies the change.
    settled_at   TIMESTAMPTZ,
    result       TEXT,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- An approval whose session is over is delivered to nobody, but it was applied.
SET LOCAL lock_timeout = '10s';
ALTER TABLE inbox_events DROP CONSTRAINT IF EXISTS inbox_events_delivered_as_check;
ALTER TABLE inbox_events ADD CONSTRAINT inbox_events_delivered_as_check
    CHECK (delivered_as IN ('reply', 'spawn', 'followup', 'dispatch', 'held_cold', 'applied'));
