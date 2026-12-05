<script lang="ts">
	import { page } from '$app/state';
	import { useAccounts, useMe, type OAuthAccount } from '#lib/queries/index.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { Breadcrumb, Heading, Text } from '@dorsk/tsumikit';
	import { ownsAccount } from '../account-editor.logic';
	import { accountCrumbs, type AccountSubPage } from './account-nav.logic';
	import { subPageOpen } from './summary.logic';
	import EnvSection from './EnvSection.svelte';
	import ToolPolicySection from './ToolPolicySection.svelte';
	import ServiceTokensSection from './ServiceTokensSection.svelte';

	let { sub }: { sub: AccountSubPage } = $props();

	const accounts = useAccounts();
	const me = useMe();

	const id = $derived(page.params.id ?? '');
	const account = $derived((accounts.data ?? []).find((a) => a.id === id));
	const owned = $derived(!!account && ownsAccount(account, me.data));
	const managed = $derived(
		!!account && account.providers.length > 0 && account.providers.every((p) => p.managed)
	);
	const open = $derived(subPageOpen(sub, { owned, managed, tokens: hasFeature('service_tokens') }));

	const TITLES: Record<AccountSubPage, () => string> = {
		env: m.account_section_env,
		guard: m.account_page_guard,
		hooks: m.account_page_hooks,
		tokens: m.account_page_tokens
	};
	const HELP: Record<AccountSubPage, () => string> = {
		env: m.account_section_env_help,
		guard: m.tool_policy_help,
		hooks: m.hook_policy_help,
		tokens: m.service_tokens_help
	};
	const title = $derived(TITLES[sub]());
	const crumbs = $derived(
		accountCrumbs(id, {
			accounts: m.accounts_title(),
			account: account?.name ?? m.common_loading(),
			leaf: title
		})
	);
</script>

{#snippet body(a: OAuthAccount)}
	{#if sub === 'env'}
		<EnvSection account={a} />
	{:else if sub === 'tokens'}
		<ServiceTokensSection account={a} />
	{:else}
		<ToolPolicySection account={a} part={sub} />
	{/if}
{/snippet}

<div class="page" data-journey="account-subpage-{sub}">
	<Breadcrumb items={crumbs} />

	{#if account}
		<div class="head">
			<Heading level={1} size="xl">{title}</Heading>
			<Text as="p" tone="muted" size="sm" measure="60ch">{HELP[sub]()}</Text>
		</div>
		{#if open}
			{@render body(account)}
		{:else if me.data}
			<Text as="p" tone="faint">{m.account_page_section_unavailable()}</Text>
		{/if}
	{:else if accounts.isLoading}
		<Text tone="faint">{m.common_loading()}</Text>
	{:else}
		<Text tone="faint">{m.account_not_found()}</Text>
	{/if}
</div>

<style>
	.page {
		display: flex;
		flex-direction: column;
		gap: var(--sp-4);
	}
	.head {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
	}
</style>
