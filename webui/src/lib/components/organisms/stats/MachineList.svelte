<script lang="ts">
	import { Text } from '@dorsk/tsumikit';
	import { now as clockNow } from '#lib/clock.svelte.ts';
	import { useMachineResources } from '#lib/queries/index.ts';
	import { machineLabel, machineTone, resourceSummary } from '#lib/stats/machines.ts';
	import { m } from '#lib/paraglide/messages.js';

	const machines = useMachineResources(() => true);
	const now = $derived(clockNow(30_000));
	const rows = $derived(
		[...(machines.data ?? [])].sort((a, b) => machineLabel(a).localeCompare(machineLabel(b)))
	);
</script>

{#if rows.length === 0}
	<Text size="sm" tone="faint">{m.settings_monitoring_empty()}</Text>
{:else}
	<ul data-journey="machine-list">
		{#each rows as r (r.machine_id)}
			{@const tone = machineTone(r, now)}
			<li>
				<span class="dot" data-tone={tone} aria-hidden="true"></span>
				<span class="name"><Text size="sm" truncate>{machineLabel(r)}</Text></span>
				<Text size="xs" tone={tone === 'unknown' ? 'faint' : 'muted'} numeric nowrap>
					{tone === 'unknown' || !r.resources ? r.liveness : resourceSummary(r.resources)}
				</Text>
			</li>
		{/each}
	</ul>
{/if}

<style>
	ul {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
	}
	li {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		column-gap: var(--sp-2);
	}
	.name {
		flex: 1 1 5rem;
		min-width: 0;
	}
	.dot {
		width: 8px;
		height: 8px;
		border-radius: 50%;
		flex: none;
		background: var(--dot-dead);
	}
	.dot[data-tone='ok'] {
		background: var(--ok);
	}
	.dot[data-tone='warn'] {
		background: var(--warn);
	}
	.dot[data-tone='danger'] {
		background: var(--danger);
	}
</style>
