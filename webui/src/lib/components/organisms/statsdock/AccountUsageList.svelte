<script lang="ts">
	import UsageDetail from '#lib/components/molecules/UsageDetail.svelte';
	import { useUsageGauge } from '#lib/components/molecules/usageGauge.svelte.ts';
	import { Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	const gauge = useUsageGauge('all');
	const rows = $derived(gauge.rows.filter((r) => r.readings.length > 0));
</script>

{#if rows.length === 0}
	<Text tone="faint" size="sm">{m.stats_dock_no_accounts()}</Text>
{:else}
	<div data-journey="account-usage"><UsageDetail {rows} /></div>
{/if}
