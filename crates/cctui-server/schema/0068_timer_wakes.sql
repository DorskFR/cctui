-- A timer that is put off keeps the time it was first due, which names its wake:
-- valid while put_off_to is the timer's time. A wake that was sent keeps its
-- words, so that one the daemon refuses can be set again.
SET LOCAL lock_timeout = '10s';
ALTER TABLE session_timers
    ADD COLUMN IF NOT EXISTS first_due_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS put_off_to TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS sent_wake UUID,
    ADD COLUMN IF NOT EXISTS sent_prompt TEXT;
