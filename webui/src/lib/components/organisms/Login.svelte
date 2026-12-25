<script lang="ts">
	import { auth } from '#lib/auth.svelte.ts';
	import { autofillSupported } from '@dorsk/kagi';
	import { untrack } from 'svelte';
	import { autoPrompt, PasskeySignIn } from './login.logic';
	import { Button, Card, Field, Input, Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import type { PasskeyConfig } from '@bindings/PasskeyConfig';

	let token = $state('');
	let err = $state('');
	let busy = $state(false);
	let passkeys = $state<PasskeyConfig | null>(null);
	const signIn = new PasskeySignIn({
		challenge: () => auth.passkeyChallenge(),
		answer: (challenge, opts) => auth.answerPasskeyChallenge(challenge, opts),
		finish: (challenge, credential) => auth.finishPasskey(challenge, credential)
	});

	const offerPasskey = $derived(!!passkeys?.available && passkeys.enrolled);

	// On a successful sign-in `auth.isAuthed` flips and the layout swaps this
	// screen out on its own.
	$effect(() => {
		let cancelled = false;
		void (async () => {
			const cfg = await untrack(() => auth.passkeyConfig());
			if (cancelled) return;
			passkeys = cfg;
			if (!cfg?.available || !cfg.enrolled) return;
			await signIn.prefetch();
			const active = navigator.userActivation?.hasBeenActive ?? false;
			const mode = autoPrompt(cfg.auto_prompt, active, await autofillSupported());
			if (cancelled) return;
			if (auth.cfAccessOnly) return;
			if (mode === 'modal') await signInWithPasskey(false);
			else if (mode === 'conditional') signIn.autofill();
		})();
		return () => {
			cancelled = true;
			signIn.dispose();
		};
	});

	async function signInWithPasskey(userInitiated: boolean) {
		err = '';
		const outcome = await signIn.modal(userInitiated);
		if (outcome === 'failed') err = m.login_passkey_failed();
		else if (outcome === 'timed-out') err = m.login_passkey_timed_out();
	}

	async function submit(e: SubmitEvent) {
		e.preventDefault();
		if (auth.cfAccessOnly || !token.trim() || busy) return;
		busy = true;
		err = '';
		try {
			// `auth.login` validates the token server-side and, on success, sets the
			// `HttpOnly` auth cookie. A bad token resolves to 401 → false.
			// Any authenticated principal (admin, user, machine) is accepted.
			const ok = await auth.login(token.trim());
			if (!ok) err = auth.adminTokenDropped ? m.login_admin_token_dropped() : m.login_invalid_token();
		} catch {
			err = m.login_server_unreachable();
		} finally {
			busy = false;
		}
	}
</script>

<div class="login">
	<Card as="form" class="stack" maxWidth="22rem" onsubmit={submit}>
		<Text size="xl" weight="bold" class="brand"><Text variant="code" tone="accent">»_</Text> cctui</Text>
		{#if auth.cfAccessError}
			<Text as="p" tone="danger" role="alert">
				{auth.cfAccessError === 'unlinked' ? m.login_cf_access_unlinked() :
					auth.cfAccessError === 'unavailable' ? m.login_cf_access_unavailable() :
					m.login_cf_access_refused()}
			</Text>
			<Button block type="button" variant={auth.cfAccessOnly ? 'primary' : undefined}
				onclick={() => void auth.init()}>{m.login_cf_access_retry()}</Button>
		{/if}
		{#if !auth.cfAccessOnly}
			<Text as="p" tone="muted">{m.login_subtitle()}</Text>
			<Field label={m.login_token_label()}>
				<Input
					mono
					type="password"
					autocomplete={offerPasskey ? 'current-password webauthn' : 'current-password'}
					placeholder={m.login_token_placeholder()}
					bind:value={token}
				/>
			</Field>
			{#if err}<Text as="div" tone="danger" size="sm">{err}</Text>{/if}
			<Button variant="primary" block type="submit" loading={busy} disabled={busy || !token.trim()}>
				{m.login_sign_in()}
			</Button>
		{/if}
		{#if offerPasskey}
			<Button block type="button" onclick={() => signInWithPasskey(true)}>
				{m.login_passkey_button()}
			</Button>
		{/if}
	</Card>
</div>

<style>
	.login {
		min-height: 100dvh;
		display: grid;
		place-items: center;
		padding: var(--sp-6);
		padding-top: max(var(--sp-6), var(--safe-top));
	}
</style>
