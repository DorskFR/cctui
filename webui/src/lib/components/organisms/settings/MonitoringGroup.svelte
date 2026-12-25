<script lang="ts">
	// One switch per machine with a daemon: a machine switched on gets a CPU /
	// memory / disk gauge in the header strip (ResourceBattery). Same query as
	// the strip, so the figures shown here are the live ones.
	import { Switch, Text } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import { useMachineResources } from '#lib/queries/index.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { machineLabel, resourceSummary } from '#lib/stats/machines.ts';

	const q = useMachineResources(() => true);
	const rows = $derived(q.data ?? []);
	const pinned = $derived(settings.monitoredMachines);
	const summary = (r: (typeof rows)[number]) =>
		r.resources ? resourceSummary(r.resources) : m.resource_gauge_unknown();
</script>

<SettingGroup title={m.settings_monitoring_title()}>
	{#if q.isPending || q.isError || rows.length === 0}
		<SettingRow label={m.settings_monitoring_machines_label()} help={m.settings_monitoring_machines_help()} selfLabelled>
			{#if q.isPending}
				<Text size="sm" tone="faint">{m.settings_monitoring_loading()}</Text>
			{:else if q.isError}
				<Text size="sm" tone="danger">{m.settings_monitoring_error()}</Text>
			{:else}
				<Text size="sm" tone="faint">{m.settings_monitoring_empty()}</Text>
			{/if}
		</SettingRow>
	{:else}
		{#each rows as r (r.machine_id)}
			{#snippet meta()}
				<span class:offline={r.liveness !== 'online'}>{r.liveness}</span> · {summary(r)}
			{/snippet}
			<SettingRow label={machineLabel(r)} helpSlot={meta} info={m.settings_monitoring_machines_help()}>
				<Switch
					label={m.settings_row_monitor_machine({ machine: machineLabel(r) })}
					bind:checked={
						() => pinned.includes(r.machine_id), (on) => settings.setMonitoredMachine(r.machine_id, on)
					}
				/>
			</SettingRow>
		{/each}
	{/if}
</SettingGroup>

<style>
	.offline {
		color: var(--danger);
	}
</style>
