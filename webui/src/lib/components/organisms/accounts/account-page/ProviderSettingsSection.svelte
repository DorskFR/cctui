<script lang="ts">
	import type { AccountProvider, OAuthAccount } from '#lib/queries/index.ts';
	import { providerLabel } from '#lib/providers.ts';
	import { Button, Card, ConfirmModal, Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import ProviderSettings from '../provider-drawer/ProviderSettings.svelte';
	import type { PageId } from '../provider-drawer/pages.logic';

	let {
		account,
		selected,
		accounts = [],
		initialPage,
		owned = false,
		onpage,
		onmoved,
		onremove,
		stays
	}: {
		account: OAuthAccount;
		selected: AccountProvider;
		accounts?: OAuthAccount[];
		initialPage?: PageId;
		owned?: boolean;
		onpage?: (page: PageId) => void;
		onmoved: () => void;
		onremove?: (p: AccountProvider) => Promise<unknown>;
		stays?: (to: URL) => boolean;
	} = $props();

	let confirmingRemove = $state(false);
	const selectedLabel = $derived(providerLabel(selected.provider));
</script>

<Card id="provider-settings" title={m.account_section_provider_settings()}>
	{#if owned}
		{#key selected.id}
			<ProviderSettings
				{account}
				provider={selected}
				{accounts}
				{initialPage}
				{onpage}
				{onmoved}
				{stays}
			/>
		{/key}
	{:else}
		<Text as="p" tone="muted" size="sm" data-journey="provider-settings-readonly">
			{m.acct_shared_settings_readonly()}
		</Text>
	{/if}
	{#if owned && onremove}
		<div class="danger" data-journey="provider-danger">
			<Text as="p" tone="muted" size="sm" measure="60ch">
				{m.providers_remove_help({ provider: selectedLabel })}
			</Text>
			<span class="spacer"></span>
			<Button size="sm" variant="danger" onclick={() => (confirmingRemove = true)}>
				{m.providers_remove({ provider: selectedLabel })}
			</Button>
		</div>
	{/if}
</Card>

{#if owned}
<ConfirmModal
	bind:open={confirmingRemove}
	tone="danger"
	title={m.providers_remove_title({ provider: selectedLabel, name: account.name })}
	message={m.providers_remove_confirm({ provider: selectedLabel, name: account.name })}
	confirmLabel={m.providers_remove({ provider: selectedLabel })}
	cancelLabel={m.common_cancel()}
	onconfirm={async () => {
		await onremove?.(selected);
	}}
/>
{/if}

<style>
	.danger {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: var(--sp-3);
		margin-top: var(--sp-4);
		padding: var(--sp-3) var(--sp-4);
		border-radius: var(--r-md);
		background: color-mix(in srgb, var(--danger) 8%, transparent);
	}
	.spacer {
		flex: 1;
	}
</style>
