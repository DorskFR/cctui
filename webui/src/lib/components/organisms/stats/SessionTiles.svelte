<script lang="ts">
	import { useMachineResources, useSessionStats } from '#lib/queries/index.ts';
	import { getLocale } from '#lib/paraglide/runtime.js';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import MetricTile from '#lib/components/molecules/MetricTile.svelte';
	import { buildMetricTiles, type MetricTileData } from '#lib/stats/sessions.ts';

	let { size = 'full', users = [] }: { size?: 'full' | 'light'; users?: readonly string[] } = $props();

	const stats = useSessionStats(() => users);
	const machines = useMachineResources(() => hasFeature('machine_spawn'));
	const tiles = $derived(
		buildMetricTiles(stats.data, hasFeature('machine_spawn') ? (machines.data ?? []) : null)
	);
	const num = (n: number) => n.toLocaleString(getLocale());
	const label = ({ key, sub }: MetricTileData) =>
		key === 'live'
			? m.home_stat_working()
			: key === 'needs_input'
				? m.home_stat_needs_input()
				: key === 'machines'
					? m.home_stat_machines_online()
					: m.home_stat_total_sessions_archived({ n: num(sub ?? 0) });
</script>

<div class="tiles {size}" data-journey="tiles">
	{#each tiles as t (t.key)}
		<div data-journey="tile" data-journey-key={t.key}>
			<MetricTile
				compact={size === 'light'}
				value={num(t.value)}
				suffix={t.suffix}
				warn={t.warn}
				label={label(t)}
				href={t.href}
			/>
		</div>
	{/each}
</div>

<style>
	.tiles {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(10rem, 1fr));
		gap: var(--sp-3);
	}
	.tiles.light {
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: var(--sp-2);
	}
</style>
