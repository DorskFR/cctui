-- One fixed-minute RPM/TPM window per rate-limited provider, shared by every
-- server replica. `window_start` is the minute the counts belong to; the first
-- write in a later minute resets both counts.
CREATE TABLE IF NOT EXISTS public.gateway_rate_budget (
    provider_id  uuid        PRIMARY KEY REFERENCES public.account_providers(id) ON DELETE CASCADE,
    window_start timestamptz NOT NULL,
    requests     integer     NOT NULL DEFAULT 0,
    tokens       bigint      NOT NULL DEFAULT 0
);
