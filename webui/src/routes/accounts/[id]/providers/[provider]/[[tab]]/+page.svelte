<script lang="ts">
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { useAccounts, useAccountActions, useMe, type AccountProvider } from '#lib/queries/index.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { providerLabel } from '#lib/providers.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { Breadcrumb, Heading, Text } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import AdapterIcon from '#lib/components/atoms/AdapterIcon.svelte';
	import ProviderColumn from '#lib/components/organisms/accounts/ProviderColumn.svelte';
	import { ownsAccount } from '#lib/components/organisms/accounts/account-editor.logic.ts';
	import {
		accountCrumbs,
		accountHref,
		editableProviders,
		pageParam,
		providerHref
	} from '#lib/components/organisms/accounts/account-page/account-nav.logic.ts';
	import ProviderSettingsSection from '#lib/components/organisms/accounts/account-page/ProviderSettingsSection.svelte';

	const accounts = useAccounts();
	const actions = useAccountActions();
	const me = useMe();

	const id = $derived(page.params.id ?? '');
	const providerId = $derived(page.params.provider ?? '');
	const rows = $derived(accounts.data ?? []);
	const account = $derived(rows.find((a) => a.id === id));
	const provider = $derived(account?.providers.find((p) => p.id === providerId));
	const label = $derived(provider ? providerLabel(provider.provider) : m.common_loading());
	const owned = $derived(!!account && ownsAccount(account, me.data));
	const managed = $derived(
		!!account && account.providers.length > 0 && account.providers.every((p) => p.managed)
	);
	const editable = $derived(
		!!account && !!provider && editableProviders(account, managed).some((p) => p.id === provider.id)
	);
	const initialPage = $derived(pageParam(page.params.tab));
	const crumbs = $derived(
		accountCrumbs(id, {
			accounts: m.accounts_title(),
			account: account?.name ?? m.common_loading(),
			leaf: label
		})
	);

	const back = () => goto(accountHref(id));
	const stays = (to: URL) => {
		const base = providerHref(id, providerId);
		return to.pathname === base || to.pathname.startsWith(`${base}/`);
	};

	function removeProvider(p: AccountProvider) {
		if (!owned) return Promise.resolve();
		return actions.removeProvider(id, p.id).then(() => {
			toasts.ok(m.accounts_provider_removed());
			back();
		});
	}
</script>

<div class="page">
	<Breadcrumb items={crumbs} />

	{#if account && provider}
		<div class="title">
			<AdapterIcon provider={provider.provider} size={22} />
			<Heading level={1} size="xl">{label}</Heading>
		</div>

		<SettingGroup>
			<ProviderColumn {provider} />
		</SettingGroup>

		{#if editable}
			<ProviderSettingsSection
				{account}
				selected={provider}
				accounts={rows}
				{initialPage}
				{owned}
				onpage={(tab) =>
					goto(providerHref(id, providerId, tab), { replace: true, reset: false })}
				onmoved={back}
				onremove={removeProvider}
				{stays}
			/>
		{:else}
			<Text as="p" tone="muted" size="sm" data-journey="provider-settings-readonly">
				{m.acct_shared_settings_readonly()}
			</Text>
		{/if}
	{:else if accounts.isLoading}
		<Text tone="faint">{m.common_loading()}</Text>
	{:else}
		<Text tone="faint">{m.account_page_provider_not_found()}</Text>
	{/if}
</div>

<style>
	.page {
		display: flex;
		flex-direction: column;
		gap: var(--sp-4);
	}
	.title {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-height: var(--control-height-default);
	}
</style>
