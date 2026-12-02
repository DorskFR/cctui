<script lang="ts">
	// One switch per machine with a daemon: a machine switched on gets a CPU /
	// memory / disk gauge in the header strip (ResourceBattery). Same query as
	// the strip, so the figures shown here are the live ones.
	import { Switch, Text } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import RowInfo from './RowInfo.svelte';
	import { useMachineResources } from '#lib/queries/index.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { machineLabel, pctOf } from '#lib/components/molecules/resource-gauge.logic.ts';

	const q = useMachineResources(() => true);
	const rows = $derived(q.data ?? []);
	const pinned = $derived(settings.monitoredMachines);
	const pctText = (v: number | null | undefined) => {
		const p = pctOf(v);
		return p === null ? '?' : `${p}%`;
	};
	function summary(r: (typeof rows)[number]): string {
		if (!r.resources) return m.resource_gauge_unknown();
		return `${m.resource_gauge_cpu()} ${pctText(r.resources.cpu_pct)} · ${m.resource_gauge_mem()} ${pctText(r.resources.mem_pct)} · ${m.resource_gauge_disk()} ${pctText(r.resources.disk_pct)}`;
	}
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
				<RowInfo text={m.settings_monitoring_machines_help()} />
			{/snippet}
			<SettingRow label={machineLabel(r)} helpSlot={meta}>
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
