<script lang="ts">
	import type { OAuthAccount } from '#lib/queries/index.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import AccountAvatar from '#lib/components/molecules/AccountAvatar.svelte';
	import { Heading, IconButton, Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let {
		account,
		owner = null,
		owned = false,
		editing = $bindable(false),
		ontoggle = () => (editing = !editing)
	}: {
		account: OAuthAccount;
		owner?: string | null;
		owned?: boolean;
		editing?: boolean;
		ontoggle?: () => void;
	} = $props();

	const meta = $derived(
		[
			owner ? m.accounts_owner_meta({ owner }) : null,
			hasFeature('account_sharing')
				? m.account_page_weight({ weight: String(account.pool_weight ?? 1) })
				: null
		]
			.filter(Boolean)
			.join(' · ')
	);
</script>

<div class="head" data-journey="account-header">
	<AccountAvatar emoji={account.emoji} name={account.name} id={account.id} size={32} decorative />
	<div class="title">
		<Heading level={1} size="xl" wrap="anywhere">{account.name}</Heading>
		{#if meta}<Text as="span" size="xs" tone="faint">{meta}</Text>{/if}
	</div>
	<span class="spacer"></span>
	{#if owned}
		<IconButton
			icon="edit"
			label={m.account_page_edit_identity()}
			title={m.account_page_edit_identity()}
			pressed={editing}
			onclick={ontoggle}
		/>
	{/if}
</div>

<style>
	.head {
		display: flex;
		align-items: center;
		gap: var(--sp-3);
		min-width: 0;
	}
	.title {
		display: flex;
		flex-direction: column;
		min-width: 0;
	}
	.spacer {
		flex: 1;
	}
</style>
