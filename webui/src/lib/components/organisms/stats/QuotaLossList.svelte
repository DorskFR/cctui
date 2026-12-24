<script lang="ts">
	import { Text } from '@dorsk/tsumikit';
	import { useUsageLedger } from '#lib/queries/index.ts';
	import { accountLosses } from '#lib/stats/ledger.ts';
	import { windowLabelFromKey } from '#lib/components/molecules/usage-windows.ts';
	import { getLocale } from '#lib/paraglide/runtime.js';
	import { m } from '#lib/paraglide/messages.js';

	const weekAgo = new Date(Date.now() - 7 * 24 * 3600_000).toISOString();
	const ledger = useUsageLedger(() => weekAgo);
	const losses = $derived(accountLosses(ledger.data).filter((l) => l.last));
	const when = (iso: string) =>
		new Date(iso).toLocaleString(getLocale(), { weekday: 'short', hour: '2-digit', minute: '2-digit' });
</script>

{#if losses.length > 0}
	<ul data-journey="quota-losses">
		{#each losses as l (l.account_id)}
			<li>
				<Text size="xs">{l.emoji} {l.name}</Text>
				<Text size="xs" tone="muted" numeric>
					{m.stats_ledger_last({
						pct: Math.round(l.last!.unused_pct),
						window: windowLabelFromKey(l.last!.window_key),
						when: when(l.last!.resets_at)
					})}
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
		gap: var(--sp-1);
	}
	li {
		display: flex;
		flex-wrap: wrap;
		justify-content: space-between;
		column-gap: var(--sp-2);
	}
</style>
