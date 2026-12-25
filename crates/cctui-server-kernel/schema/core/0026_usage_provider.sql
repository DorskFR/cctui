-- The provider that served each usage row, so an account's windows keep what was
-- spent on it when the session moves to another account. NULL on rows written
-- before this column or whose provider is not known: those still count for the
-- account the session is bound to. No foreign key: usage outlives a provider.
SET LOCAL lock_timeout = '10s';
ALTER TABLE public.session_token_usage ADD COLUMN IF NOT EXISTS provider_id uuid;

-- Built here only while the table is small. A populated table takes a full heap
-- pass that would hold its writes, so it is built out of band with
-- CREATE INDEX CONCURRENTLY under the same name (index_backfill).
DO $$
BEGIN
    IF (SELECT count(*) FROM (SELECT 1 FROM public.session_token_usage LIMIT 20001) s) <= 20000 THEN
        CREATE INDEX IF NOT EXISTS idx_session_token_usage_provider_created
            ON public.session_token_usage (provider_id, created_at)
            WHERE provider_id IS NOT NULL;
    END IF;
END
$$;

-- Metered usage of service tokens. They have no session, so their calls cannot
-- be rows of session_token_usage.
CREATE TABLE IF NOT EXISTS public.service_token_usage (
    token_session_id text NOT NULL,
    message_id text NOT NULL,
    provider_id uuid NOT NULL REFERENCES public.account_providers (id) ON DELETE CASCADE,
    model text,
    input_tokens bigint DEFAULT 0 NOT NULL,
    output_tokens bigint DEFAULT 0 NOT NULL,
    cache_read_tokens bigint DEFAULT 0 NOT NULL,
    cache_creation_tokens bigint DEFAULT 0 NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT service_token_usage_pkey PRIMARY KEY (token_session_id, message_id)
);

CREATE INDEX IF NOT EXISTS idx_service_token_usage_provider_created
    ON public.service_token_usage USING btree (provider_id, created_at);
