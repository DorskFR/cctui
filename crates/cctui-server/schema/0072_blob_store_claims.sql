-- The external blob stores this database may delete from. A store carries a
-- marker object with one of these tokens, and every sweep replaces it: another
-- database, or an older copy of this one, does not know the current token.
-- `next` is written here before it is written to the store. `place` is the
-- store the claim is for. After `taken_at` the claim rests for a while before it
-- lets anything be deleted. `delete_unknown_until` lets a person overrule the
-- stop of a sweep that finds too many objects without a row.
SET LOCAL lock_timeout = '10s';
CREATE TABLE IF NOT EXISTS public.blob_store_claims (
    token                uuid        PRIMARY KEY,
    next                 uuid        NOT NULL,
    place                text,
    taken_at             timestamptz NOT NULL DEFAULT now(),
    renewed_at           timestamptz NOT NULL DEFAULT now(),
    delete_unknown_until timestamptz
);
