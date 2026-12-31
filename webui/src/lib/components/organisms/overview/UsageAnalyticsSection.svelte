<script lang="ts">
	import type { UsageAnalytics } from '@bindings/UsageAnalytics';
	import { useUsageAnalytics } from '#lib/queries/index.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { Card, Cluster, SegmentedControl, Stack, Text } from '@dorsk/tsumikit';
	import TokensOverTime from './TokensOverTime.svelte';
	import ModelBreakdown from './ModelBreakdown.svelte';
	import ActivityHeatmap from './ActivityHeatmap.svelte';
	import CacheLossCard from './CacheLossCard.svelte';
	import { RANGES, hasUsage, type Granularity } from './usage-analytics';

	// The range drives every card in this section and nothing above it (the
	// tiles and the windows table are fixed windows), so the selector lives
	// here, right above the charts it changes.
	let {
		rangeKey = $bindable('30d'),
		size = 'full',
		users = []
	}: {
		rangeKey?: string;
		/** `light` stacks the charts bare, for a narrow panel. */
		size?: 'full' | 'light';
		users?: readonly string[];
	} = $props();

	const rangeOptions = RANGES.map((r) => ({ value: r.key, label: r.key }));
	const range = $derived(RANGES.find((r) => r.key === rangeKey) ?? RANGES[2]);
	const q = useUsageAnalytics(() => range.days, () => users);
	const data = $derived(q.data);
	const show = $derived(hasUsage(data));
</script>

{#snippet overTime(data: UsageAnalytics)}
	<Stack gap="var(--sp-3)">
		<Text size="sm" weight="semibold">
			{data.granularity === 'hour' ? m.home_usage_tokens_per_hour() : m.home_usage_tokens_per_day()}
		</Text>
		<TokensOverTime
			buckets={data.buckets}
			days={range.days}
			granularity={data.granularity as Granularity}
		/>
	</Stack>
{/snippet}

{#snippet models(data: UsageAnalytics)}
	<Stack gap="var(--sp-3)">
		<Text size="sm" weight="semibold">{m.home_usage_models_output()}</Text>
		{#if data.models.length}
			<ModelBreakdown models={data.models} />
		{:else}
			<Text tone="faint" size="sm">{m.home_usage_no_data()}</Text>
		{/if}
	</Stack>
{/snippet}

{#snippet heatmap(data: UsageAnalytics)}
	<Stack gap="var(--sp-3)">
		<Cluster gap="var(--sp-3)" align="baseline">
			<Text size="sm" weight="semibold">{m.home_usage_heatmap()}</Text>
			<Text size="xs" tone="faint">{m.home_usage_heatmap_caption()}</Text>
		</Cluster>
		<ActivityHeatmap cells={data.heatmap} />
	</Stack>
{/snippet}

<Stack gap="var(--sp-3)">
	<Cluster gap="var(--sp-3)" justify="space-between">
		{#if size === 'full'}<Text size="sm" weight="semibold">{m.home_usage_title()}</Text>{/if}
		<span data-journey="range">
			<SegmentedControl
				bind:value={rangeKey}
				options={rangeOptions}
				label={m.home_usage_range_label()}
			/>
		</span>
	</Cluster>
	{#if q.isLoading || !show || !data}
		{@const note = q.isLoading ? m.common_loading() : m.home_usage_no_data()}
		{#if size === 'light'}
			<Text tone="faint" size="sm">{note}</Text>
		{:else}
			<Card><Text tone="faint">{note}</Text></Card>
		{/if}
	{:else if size === 'light'}
		{@render overTime(data)}
		{@render models(data)}
		{@render heatmap(data)}
	{:else}
		<div class="charts">
			<div class="split">
				<Card>{@render overTime(data)}</Card>
				<Card>{@render models(data)}</Card>
			</div>
		</div>
		<Card>{@render heatmap(data)}</Card>
		<CacheLossCard days={range.days} {users} />
	{/if}
</Stack>

<style>
	.charts {
		container-type: inline-size;
	}
	.split {
		display: grid;
		grid-template-columns: minmax(0, 1.4fr) minmax(0, 1fr);
		gap: var(--sp-3);
	}
	@container (max-width: 48rem) {
		.split {
			grid-template-columns: minmax(0, 1fr);
		}
	}
</style>
