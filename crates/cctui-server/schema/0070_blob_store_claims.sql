-- The external blob stores this database may delete from. A store carries a
-- marker object with one of these tokens, and every sweep replaces it: another
-- database, or an older copy of this one, does not know the current token.
-- `next` is written here before it is written to the store.
SET LOCAL lock_timeout = '10s';
CREATE TABLE IF NOT EXISTS public.blob_store_claims (
    token      uuid        PRIMARY KEY,
    next       uuid        NOT NULL,
    renewed_at timestamptz NOT NULL DEFAULT now()
);
