ALTER TABLE session_timers
    ADD COLUMN sent_due_at timestamptz,
    ADD COLUMN refusal_retry_at timestamptz;

-- The prior server already charged these attempts when it enqueued them.
-- Retire their old markers without rearming them or blocking newer timers.
UPDATE session_timers SET sent_wake = NULL, sent_prompt = NULL
WHERE sent_wake IS NOT NULL AND sent_due_at IS NULL;
