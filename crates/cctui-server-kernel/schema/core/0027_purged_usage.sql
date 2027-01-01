-- What deleted sessions had used, without naming one. A slot is a quarter of an
-- hour: every time zone's day and hour starts on one. `used_at` is the latest
-- use in it, so a rolling limit lets go of it late rather than early.
CREATE TABLE IF NOT EXISTS public.purged_usage (
    slot                  TIMESTAMPTZ NOT NULL,
    user_id               UUID NOT NULL REFERENCES public.users (id) ON DELETE CASCADE,
    -- The accounts whose limits it counts for.
    charged               UUID[] NOT NULL,
    -- The account whose price list applies; the nil id for none.
    priced_by             UUID NOT NULL,
    model                 TEXT NOT NULL,
    session_model         TEXT NOT NULL,
    used_at               TIMESTAMPTZ NOT NULL,
    requests              BIGINT NOT NULL,
    input_tokens          BIGINT NOT NULL,
    output_tokens         BIGINT NOT NULL,
    cache_read_tokens     BIGINT NOT NULL,
    cache_creation_tokens BIGINT NOT NULL,
    PRIMARY KEY (slot, user_id, charged, priced_by, model, session_model)
);
CREATE INDEX IF NOT EXISTS purged_usage_used_at_idx ON public.purged_usage (used_at);
