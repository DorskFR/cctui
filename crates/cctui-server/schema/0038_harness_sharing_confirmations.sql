-- Consent to run a harness on a personal entitlement someone else owns: one
-- row per spawner, machine and machine owner, so either changing asks again.
CREATE TABLE public.harness_sharing_confirmations (
    user_id       uuid NOT NULL,
    machine_id    uuid NOT NULL REFERENCES public.machines(id) ON DELETE CASCADE,
    machine_owner uuid NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    harness       text NOT NULL,
    confirmed_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, machine_id, machine_owner, harness)
);
