-- From when a passkey stands for the person themselves: whoever has their key from a
-- file can add one. An older server inserts without it, and then it waits too.
ALTER TABLE webauthn_credentials ADD COLUMN IF NOT EXISTS counts_from timestamptz;
UPDATE webauthn_credentials SET counts_from = created_at + interval '7 days' WHERE counts_from IS NULL;
ALTER TABLE webauthn_credentials ALTER COLUMN counts_from SET DEFAULT now() + interval '7 days';
ALTER TABLE webauthn_credentials ALTER COLUMN counts_from SET NOT NULL;
