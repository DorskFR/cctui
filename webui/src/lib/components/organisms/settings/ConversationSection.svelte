<script lang="ts">
	import { Input, SegmentedControl, Switch } from '@dorsk/tsumikit';
	import type { SegmentOption } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import AutoFollowupGroup from './AutoFollowupGroup.svelte';
	import EditorRow from './EditorRow.svelte';
	import { settings } from '#lib/settings.svelte.ts';
	import { clampFollowupWhenCold } from '#lib/followup.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	const followupColdOptions: SegmentOption[] = [
		{ value: 'auto', label: m.settings_followup_when_cold_auto() },
		{ value: 'modal', label: m.settings_followup_when_cold_modal() },
		{ value: 'offer', label: m.settings_followup_when_cold_offer() },
		{ value: 'off', label: m.settings_followup_when_cold_off() }
	];
</script>

<SettingSection id="conversation" icon="◰" title={m.settings_group_conversation()}>
	<SettingGroup>
		{#if hasFeature('automation') && hasFeature('machine_spawn')}
			<SettingRow
				label={m.settings_followup_when_cold_label()}
				help={m.settings_followup_when_cold_help()}
				selfLabelled
			>
				<SegmentedControl
					options={followupColdOptions}
					label={m.settings_followup_when_cold_label()}
					control
					bind:value={
						() => settings.followupWhenCold,
						(v) => settings.setFollowupWhenCold(clampFollowupWhenCold(v))
					}
				/>
			</SettingRow>
			<SettingRow label={m.settings_prefer_followup_label()} help={m.settings_prefer_followup_help()}>
				<Switch
					bind:checked={() => settings.preferFollowupOverFork, (v) => settings.setPreferFollowupOverFork(v)}
					label={m.settings_prefer_followup_label()}
				/>
			</SettingRow>
		{/if}
		<EditorRow
			label={m.settings_agents_label()}
			help={settings.coldHold
				? m.settings_agents_summary({ tokens: settings.coldHoldMinTokens })
				: m.settings_agents_summary_off()}
			server
			size="md"
		>
			<SettingGroup>
				<SettingRow label={m.settings_cold_hold_switch_label()} help={m.settings_cold_hold_switch_help()} server>
					<Switch
						bind:checked={() => settings.coldHold, (on) => settings.setColdHold(on)}
						label={m.settings_cold_hold_switch_label()}
					/>
				</SettingRow>
				{#if settings.coldHold}
					<SettingRow label={m.settings_cold_hold_label()} help={m.settings_cold_hold_help()} server>
						<Input
							type="number"
							min="0"
							step="1000"
							value={settings.coldHoldMinTokens}
							onchange={(e: Event) => {
								const el = e.currentTarget as HTMLInputElement;
								settings.setColdHoldMinTokens(el.value === '' ? Number.NaN : Number(el.value));
								el.value = String(settings.coldHoldMinTokens);
							}}
							aria-label={m.settings_cold_hold_label()}
						/>
					</SettingRow>
				{/if}
				{#if hasFeature('child_sessions')}
					<SettingRow label={m.settings_agent_answers_permission_label()} help={m.settings_agent_answers_help()} server>
						<Switch
							bind:checked={() => settings.agentAnswers.permission, (permission) => settings.setAgentAnswers({ permission })}
							label={m.settings_agent_answers_permission_label()}
						/>
					</SettingRow>
					<SettingRow label={m.settings_agent_answers_trust_label()} help={m.settings_agent_answers_trust_help()} server>
						<Switch
							bind:checked={() => settings.agentAnswers.trust, (trust) => settings.setAgentAnswers({ trust })}
							label={m.settings_agent_answers_trust_label()}
						/>
					</SettingRow>
				{/if}
				{#if hasFeature('automation')}
					<SettingRow label={m.settings_schedules_without_asking_label()} help={m.settings_schedules_without_asking_help()} server>
						<Switch
							bind:checked={() => settings.schedulesWithoutAsking, (on) => settings.setSchedulesWithoutAsking(on)}
							label={m.settings_schedules_without_asking_label()}
						/>
					</SettingRow>
				{/if}
			</SettingGroup>
		</EditorRow>
		{#if hasFeature('automation')}
			<SettingRow
				label={m.settings_auto_resume_label()}
				help={m.settings_auto_resume_help()}
				journey="setting"
				journeyKey="auto-resume"
			>
				<Switch
					bind:checked={() => settings.autoResumeOnConnectionLoss, (v) => settings.setAutoResumeOnConnectionLoss(v)}
					label={m.settings_auto_resume_label()}
				/>
			</SettingRow>
		{/if}
		<SettingRow label={m.settings_archive_shortcut_label()} help={m.settings_archive_shortcut_help()}>
			<Switch
				bind:checked={() => settings.state.display.archiveShortcut, () => settings.toggleArchiveShortcut()}
				label={m.settings_archive_shortcut_label()}
			/>
		</SettingRow>
		<SettingRow label={m.settings_archive_done_button_label()} help={m.settings_archive_done_button_help()}>
			<Switch
				bind:checked={() => settings.archiveDoneButton, (v) => settings.setArchiveDoneButton(v)}
				label={m.settings_archive_done_button_label()}
			/>
		</SettingRow>
	</SettingGroup>
	{#if hasFeature('automation') && hasFeature('machine_spawn')}
		<AutoFollowupGroup />
	{/if}
</SettingSection>
