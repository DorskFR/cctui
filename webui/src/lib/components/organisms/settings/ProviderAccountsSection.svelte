<script lang="ts">
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import AccountsPanel from '#lib/components/organisms/accounts/AccountsPanel.svelte';
	import { Input } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { LIMIT_RESET_WARN_DAYS_MAX, settings } from '#lib/settings.svelte.ts';

	let { active = false }: { active?: boolean } = $props();

	function onWarnDays(e: Event) {
		settings.setLimitResetWarnDays((e.currentTarget as HTMLInputElement).valueAsNumber);
	}
</script>

<SettingSection id="provider-accounts" icon="⚷" title={m.settings_sec_provider_accounts()}>
	<SettingGroup>
		<SettingRow
			label={m.settings_provider_accounts_label()}
			help={m.settings_provider_accounts_help()}
			selfLabelled
			wide
		/>
		<SettingRow label={m.reset_soon_setting_label()} help={m.reset_soon_setting_help()}>
			<Input
				type="number"
				min="1"
				max={String(LIMIT_RESET_WARN_DAYS_MAX)}
				step="1"
				value={settings.limitResetWarnDays}
				onchange={onWarnDays}
				aria-label={m.reset_soon_setting_label()}
				data-setting="limit-reset-warn-days"
			/>
		</SettingRow>
	</SettingGroup>
	{#if active}
		<AccountsPanel />
	{/if}
</SettingSection>
