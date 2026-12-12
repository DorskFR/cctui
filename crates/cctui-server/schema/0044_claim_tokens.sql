-- The generation of the claim that holds a lane, an inbox batch or a turn.
-- Releases and settlements match it, so an owner that stalled past its lease
-- cannot write over its successor. NULL: unclaimed, or claimed by a replica
-- that predates the column.
ALTER TABLE inbox_lanes ADD COLUMN IF NOT EXISTS claim_token UUID;
ALTER TABLE inbox_events ADD COLUMN IF NOT EXISTS claim_token UUID;
ALTER TABLE dispatched_turns ADD COLUMN IF NOT EXISTS claim_token UUID;
