<script lang="ts">
	import UsageDetail from '#lib/components/molecules/UsageDetail.svelte';
	import { useUsageGauge } from '#lib/components/molecules/usageGauge.svelte.ts';
	import { Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	const gauge = useUsageGauge('all');
</script>

{#if gauge.rows.length === 0}
	<Text tone="faint" size="sm">{m.stats_dock_no_accounts()}</Text>
{:else}
	<div data-journey="account-usage"><UsageDetail rows={gauge.rows} /></div>
{/if}
