-- A dispatch sent to an enrolled dispatcher and not yet answered, keyed by the
-- frame's request_id so a late or replayed reply settles it exactly once.
CREATE TABLE IF NOT EXISTS public.dispatch_pending (
    request_id uuid PRIMARY KEY,
    session_id text NOT NULL,
    dispatcher_name text NOT NULL,
    dispatcher_id uuid,
    dedup_key text,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
CREATE INDEX IF NOT EXISTS dispatch_pending_created_at_idx ON public.dispatch_pending (created_at);
