-- The generation of the dispatcher claim on a delivery. Settlements match it,
-- so a send that outlived its lease cannot settle over the dispatcher that
-- took the row over. NULL: never claimed, or claimed by a replica that
-- predates the column.
ALTER TABLE notification_deliveries ADD COLUMN IF NOT EXISTS claim_token UUID;
