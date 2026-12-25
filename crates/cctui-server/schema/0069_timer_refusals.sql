-- How often the daemon refused the wake of a timer: those tries are not the
-- session's own wakes, and end by themselves.
SET LOCAL lock_timeout = '10s';
ALTER TABLE session_timers ADD COLUMN IF NOT EXISTS refusals INTEGER NOT NULL DEFAULT 0;
