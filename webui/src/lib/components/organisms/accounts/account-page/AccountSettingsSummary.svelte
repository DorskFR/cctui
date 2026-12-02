<script lang="ts">
	import { useServiceTokens, useToolPolicy, type OAuthAccount } from '#lib/queries/index.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import { Button } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { policyActive } from './tool-policy.logic';
	import { guardRuleCount, hookCount, type SettingsTarget } from './summary.logic';

	let {
		account,
		managed = false,
		open = $bindable(null)
	}: { account: OAuthAccount; managed?: boolean; open?: SettingsTarget | null } = $props();

	const policy = useToolPolicy(() => (managed ? '' : account.id));
	const tokens = useServiceTokens(() => (managed ? '' : account.id));
	const showTokens = $derived(!managed && hasFeature('service_tokens'));

	const guardValue = $derived(
		policy.data && policyActive(policy.data)
			? m.account_page_guard_on({ n: guardRuleCount(policy.data) })
			: m.account_page_guard_off()
	);

	const toggle = (t: SettingsTarget) => (open = open === t ? null : t);
</script>

{#snippet edit(target: SettingsTarget, label: string)}
	<Button
		size="sm"
		variant="link"
		aria-expanded={open === target}
		aria-label={m.account_page_edit_aria({ section: label })}
		onclick={() => toggle(target)}
	>
		{open === target ? m.account_page_close() : m.account_page_edit()}
	</Button>
{/snippet}

<SettingGroup title={m.account_page_settings()}>
	<SettingRow
		label={m.account_section_env()}
		help={m.account_page_env_value({ n: account.env_names?.length ?? 0 })}
		selfLabelled
		journey="account-summary-env"
	>
		{@render edit('env', m.account_section_env())}
	</SettingRow>
	{#if !managed}
		<SettingRow label={m.account_page_guard()} help={guardValue} selfLabelled journey="account-summary-guard">
			{@render edit('guard', m.account_page_guard())}
		</SettingRow>
		<SettingRow
			label={m.account_page_hooks()}
			help={m.account_page_hooks_value({ n: hookCount(policy.data) })}
			selfLabelled
			journey="account-summary-hooks"
		>
			{@render edit('guard', m.account_page_hooks())}
		</SettingRow>
		{#if showTokens}
			<SettingRow
				label={m.account_page_tokens()}
				help={m.account_page_tokens_value({ n: tokens.data?.length ?? 0 })}
				selfLabelled
				journey="account-summary-tokens"
			>
				{@render edit('tokens', m.account_page_tokens())}
			</SettingRow>
		{/if}
	{/if}
</SettingGroup>
