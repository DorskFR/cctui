<script lang="ts">
	import { Button, SegmentedControl, Switch } from '@dorsk/tsumikit';
	import type { SegmentOption } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import MonitoringGroup from './MonitoringGroup.svelte';
	import EditorRow from './EditorRow.svelte';
	import { useMachineResources } from '#lib/queries/index.ts';
	import {
		settings,
		type NavPosition,
		type SpawnDockSettings,
		type SpawnDockSide
	} from '#lib/settings.svelte.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	const sl = $derived(settings.state.sessionList);

	type Panel = {
		key: string;
		label: string;
		help: string;
		dock: SpawnDockSettings;
		set: (patch: Partial<SpawnDockSettings>) => void;
	};
	const panels = $derived<Panel[]>([
		{
			key: 'launch',
			label: m.settings_spawn_title(),
			help: m.settings_spawn_dock_help(),
			dock: settings.spawnDock,
			set: (p) => settings.setSpawnDock(p)
		},
		{
			key: 'stats',
			label: m.settings_stats_title(),
			help: m.settings_stats_dock_help(),
			dock: settings.statsDock,
			set: (p) => settings.setStatsDock(p)
		},
		{
			key: 'conversation',
			label: m.settings_group_conversation(),
			help: m.settings_conversation_dock_help(),
			dock: settings.conversationDock,
			set: (p) => settings.setConversationDock(p)
		}
	]);

	const sideOptions: SegmentOption[] = [
		{ value: 'left', label: m.settings_spawn_dock_side_left() },
		{ value: 'right', label: m.settings_spawn_dock_side_right() }
	];
	const sideOff = sideOptions.map((o) => ({ ...o, disabled: true }));
	const navOptions: SegmentOption[] = [
		{ value: 'top', label: m.settings_nav_position_top() },
		{ value: 'bottom', label: m.settings_nav_position_bottom() }
	];
	const widthOptions: SegmentOption[] = [
		{ value: 'default', label: m.settings_list_width_default() },
		{ value: 'wide', label: m.settings_list_width_wide() },
		{ value: 'ultra', label: m.settings_list_width_ultra() },
		{ value: 'full', label: m.settings_list_width_full() }
	];
	const densityOptions: SegmentOption[] = [
		{ value: 'normal', label: m.settings_row_density_normal() },
		{ value: 'compact', label: m.settings_row_density_compact() }
	];

	const monitored = useMachineResources(() => hasFeature('machine_spawn'));
	const monitoringSummary = $derived(
		m.settings_sheet_monitoring_summary({
			on: (monitored.data ?? []).filter((r) => settings.monitoredMachines.includes(r.machine_id)).length,
			total: monitored.data?.length ?? 0
		})
	);
</script>

<SettingSection id="layout" icon="▦" title={m.settings_sec_layout()}>
	<SettingGroup>
		<SettingRow label={m.settings_nav_position_label()} help={m.settings_nav_position_help()} selfLabelled>
			<SegmentedControl
				options={navOptions}
				label={m.settings_nav_position_label()}
				control
				bind:value={() => settings.nav, (v) => settings.setNav(v as NavPosition)}
			/>
		</SettingRow>
		<SettingRow label={m.settings_list_width_label()} help={m.settings_list_width_help()} selfLabelled>
			<SegmentedControl
				options={widthOptions}
				label={m.settings_list_width_label()}
				control
				bind:value={() => sl.width, (v) => settings.setSessionList({ width: v as typeof sl.width })}
			/>
		</SettingRow>
		<SettingRow label={m.settings_account_names_label()} help={m.settings_account_names_help()}>
			<Switch
				bind:checked={() => sl.accountNames, (v) => settings.setSessionList({ accountNames: v })}
				label={m.settings_account_names_label()}
			/>
		</SettingRow>
		<SettingRow label={m.settings_row_density_label()} help={m.settings_row_density_help()} selfLabelled>
			<SegmentedControl
				options={densityOptions}
				label={m.settings_row_density_label()}
				control
				bind:value={() => sl.density, (v) => settings.setSessionList({ density: v as typeof sl.density })}
			/>
		</SettingRow>
	</SettingGroup>

	<SettingGroup title={m.settings_panels_title()}>
		{#each panels as p (p.key)}
			{#snippet panelHelp()}
				{p.dock.width ? `${p.dock.width}px` : m.settings_panels_width_default()}
			{/snippet}
			<SettingRow
				label={p.label}
				helpSlot={panelHelp}
				info={p.help}
				selfLabelled
				journey={p.key === 'conversation' ? 'setting' : undefined}
				journeyKey={p.key === 'conversation' ? 'conversation-dock' : undefined}
			>
				<span class="panel" data-panel={p.key}>
					{#if p.dock.width}
						<Button
							size="sm"
							variant="ghost"
							aria-label={m.settings_panels_width_reset_named({ panel: p.label })}
							onclick={() => p.set({ width: undefined })}
						>
							{m.settings_reset()}
						</Button>
					{/if}
					<SegmentedControl
						options={p.dock.enabled ? sideOptions : sideOff}
						label={m.settings_panels_side_named({ panel: p.label })}
						control
						bind:value={() => p.dock.side, (v) => p.set({ side: v as SpawnDockSide })}
					/>
					<Switch
						bind:checked={() => p.dock.enabled, (v) => p.set({ enabled: v })}
						label={m.settings_panels_visible_named({ panel: p.label })}
					/>
				</span>
			</SettingRow>
		{/each}
		<SettingRow label={m.settings_spawn_dock_fold_label()} help={m.settings_spawn_dock_fold_help()}>
			<Switch
				bind:checked={() => settings.spawnDock.foldOnChat !== false, (v) => settings.setSpawnDock({ foldOnChat: v })}
				label={m.settings_spawn_dock_fold_label()}
			/>
		</SettingRow>
	</SettingGroup>

	{#if hasFeature('machine_spawn')}
		<SettingGroup>
			<EditorRow
				label={m.settings_monitoring_title()}
				help={monitoringSummary}
				info={m.settings_monitoring_machines_help()}
			>
				<MonitoringGroup />
			</EditorRow>
		</SettingGroup>
	{/if}
</SettingSection>

<style>
	.panel {
		display: inline-flex;
		align-items: center;
		justify-content: flex-end;
		flex-wrap: wrap;
		gap: var(--sp-2);
	}
</style>
