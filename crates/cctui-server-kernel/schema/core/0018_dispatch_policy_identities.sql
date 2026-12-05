-- Task identities a policy-bound user may select; empty leaves only the
-- dispatcher's owner able to pick one.
ALTER TABLE public.dispatch_policies ADD COLUMN IF NOT EXISTS identities text[] NOT NULL DEFAULT '{}';
