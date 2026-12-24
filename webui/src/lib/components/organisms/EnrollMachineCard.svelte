<script lang="ts">
	import { apiOrigin } from '#lib/config.ts';
	import { errMessage } from '#lib/api.ts';
	import { copyText } from '#lib/clipboard.ts';
	import { ENROLL_TOKEN_MINUTES, enrollCommand, enrollScopes } from '#lib/enroll.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { useMe, useUserActions, useVersion } from '#lib/queries/index.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { Button, Card, Stack, Text } from '@dorsk/tsumikit';
	import { hasFeature } from '#lib/features.svelte.ts';

	const me = useMe();
	const version = useVersion();
	const actions = useUserActions();

	let token = $state<string | null>(null);
	let minting = $state(false);

	/** An ended one enrolls nothing: the button offers a new one again. */
	$effect(() => {
		if (!token) return;
		const ends = setTimeout(() => (token = null), ENROLL_TOKEN_MINUTES * 60_000);
		return () => clearTimeout(ends);
	});

	const mayEnroll = $derived(!!me.data?.user_id && me.data.scopes.includes('enroll'));
	const command = $derived(enrollCommand(version.data, apiOrigin(), token));

	async function mint() {
		const uid = me.data?.user_id;
		if (!uid || minting) return;
		minting = true;
		try {
			const expires = new Date(Date.now() + ENROLL_TOKEN_MINUTES * 60_000);
			const minted = await actions.mintKey(
				uid,
				m.home_enroll_token_label(),
				enrollScopes(me.data!.scopes),
				expires
			);
			token = minted.key;
		} catch (e) {
			toasts.error(errMessage(e));
		} finally {
			minting = false;
		}
	}
</script>

{#if hasFeature('machine_spawn')}
	<Card padding="md">
		<Stack data-journey="enroll">
			<Text weight="bold">{m.home_enroll_title()}</Text>
			<Text as="p" tone="muted" size="sm">{m.home_enroll_install()}</Text>
			<div class="cmd" data-journey="enroll-cmd">
				<div class="cmd-text"><Text as="div" variant="code">{command}</Text></div>
				{#if token}
					<Button size="sm" data-journey="enroll-copy" onclick={() => copyText(command)}>{m.common_copy()}</Button>
				{:else}
					<Button size="sm" data-journey="enroll-copy" disabled={!mayEnroll || minting} onclick={mint}>
						{m.home_enroll_create()}
					</Button>
				{/if}
			</div>
			<Text as="p" tone="muted" size="sm">
				{#if me.data && !mayEnroll}
					{m.home_enroll_no_scope()}
				{:else}
					{m.home_enroll_expiry({ minutes: ENROLL_TOKEN_MINUTES })}
				{/if}
			</Text>
		</Stack>
	</Card>
{/if}

<style>
	.cmd {
		display: flex;
		align-items: flex-start;
		gap: var(--sp-2);
		padding: var(--sp-2) var(--sp-3);
		background: var(--bg);
		border-radius: var(--r-md);
		font-size: var(--fs-xs);
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}
	.cmd-text {
		flex: 1;
		min-width: 0;
	}
</style>
