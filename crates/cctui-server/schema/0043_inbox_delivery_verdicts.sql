-- The daemon's verdict on a reply an inbox or scheduled row handed it.
-- delivery_verdict: awaiting | confirmed | unconfirmed, or refused while the
-- row is still claimed. NULL: delivered without a tracked command.
ALTER TABLE inbox_events ADD COLUMN IF NOT EXISTS command_id UUID;
ALTER TABLE inbox_events ADD COLUMN IF NOT EXISTS delivery_verdict TEXT;

CREATE INDEX IF NOT EXISTS inbox_events_command
    ON inbox_events (command_id) WHERE command_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS inbox_events_awaiting_verdict
    ON inbox_events (delivered_at) WHERE delivery_verdict = 'awaiting';
