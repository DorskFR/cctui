<script lang="ts">
	import { OptionButton, Switch, Text } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import MacrosGroup from './MacrosGroup.svelte';
	import DenyRulesEditor from './DenyRulesEditor.svelte';
	import ProfilesGroup from './ProfilesGroup.svelte';
	import EditorRow from './EditorRow.svelte';
	import { useProfiles } from '#lib/queries/index.ts';
	import { settings, type HarnessMode } from '#lib/settings.svelte.ts';
	import { activeCount } from '#lib/denyRules.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	// The harness mode reaches a connected daemon within ~1 s.
	const harnessMode = $derived(settings.harnessMode);
	const harnessOpts: { v: HarnessMode; label: string; help: string }[] = [
		{ v: 'bg', label: m.settings_harness_bg_label(), help: m.settings_harness_bg_help() },
		{ v: 'sdk', label: m.settings_harness_sdk_label(), help: m.settings_harness_sdk_help() },
		{
			v: 'oneshot',
			label: m.settings_harness_oneshot_label(),
			help: m.settings_harness_oneshot_help()
		}
	];
	const sessionEmojiPrefix = $derived(settings.sessionEmojiPrefix);
	const profiles = useProfiles(() => hasFeature('machine_spawn') && hasFeature('profiles'));
	const profileCount = $derived(profiles.data?.length ?? 0);
</script>

<SettingSection id="launch" icon="▶" title={m.settings_sec_launch()}>
	<SettingGroup>
		{#if hasFeature('machine_spawn') && hasFeature('profiles')}
			<EditorRow
				label={m.settings_profiles_label()}
				help={m.settings_sheet_profiles_summary({ count: profileCount })}
				info={m.settings_profiles_help()}
			>
				<ProfilesGroup />
			</EditorRow>
		{/if}
		<SettingRow
			label={m.settings_harness_execution_label()}
			info={hasFeature('machine_spawn') ? m.settings_execution_desc() : undefined}
			server
			wide
			selfLabelled
		>
			<div class="radios" role="radiogroup" aria-label={m.settings_harness_execution_label()} data-journey="harness-mode">
				{#each harnessOpts as o (o.v)}
					<OptionButton
						block
						align="start"
						selected={harnessMode === o.v}
						role="radio"
						aria-checked={harnessMode === o.v}
						onclick={() => settings.setHarnessMode(o.v)}
					>
						<span class="radio-body">
							<Text weight="semibold" size="sm" as="span">{o.label}</Text>
							<Text size="xs" tone="faint" as="span">{o.help}</Text>
						</span>
					</OptionButton>
				{/each}
			</div>
		</SettingRow>
		<EditorRow
			label={m.deny_rules_title()}
			help={m.deny_rules_summary({ count: activeCount(settings.denyRules) })}
			info={m.deny_rules_intro()}
			server
			size="md"
		>
			<DenyRulesEditor />
		</EditorRow>
		<SettingRow label={m.settings_session_emoji_label()} help={m.settings_session_emoji_help()} server>
			<Switch
				bind:checked={() => sessionEmojiPrefix, (v) => settings.setSessionEmojiPrefix(v)}
				label={m.settings_session_emoji_label()}
			/>
		</SettingRow>
	</SettingGroup>
	{#if hasFeature('machine_spawn')}
		<MacrosGroup />
	{/if}
</SettingSection>

<style>
	.radios {
		display: grid;
		grid-template-columns: repeat(3, minmax(0, 1fr));
		gap: var(--sp-2);
	}
	.radio-body {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		text-align: left;
	}
	@media (max-width: 47.999rem) {
		.radios {
			grid-template-columns: minmax(0, 1fr);
		}
	}
</style>
