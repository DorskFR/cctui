-- `spawn` gates starting sessions: every ceiling and key grant holding `dispatch`
-- keeps that ability.
INSERT INTO public.user_acls (user_id, scope)
SELECT user_id, 'spawn' FROM public.user_acls WHERE scope = 'dispatch'
ON CONFLICT (user_id, scope) DO NOTHING;

INSERT INTO public.key_acls (key_id, scope)
SELECT key_id, 'spawn' FROM public.key_acls WHERE scope = 'dispatch'
ON CONFLICT (key_id, scope) DO NOTHING;
