-- What the user can pick on an item, and the message that carries the answer:
-- it waits in the inbox for as long as the answer can be taken back.
SET LOCAL lock_timeout = '10s';
ALTER TABLE session_user_actions
    ADD COLUMN IF NOT EXISTS options JSONB,
    ADD COLUMN IF NOT EXISTS multi BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS answer_event UUID;
