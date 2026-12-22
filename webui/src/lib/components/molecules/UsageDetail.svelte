<script lang="ts">
	import { Link, Progress, Text } from '@dorsk/tsumikit';
	import AdapterIcon from '#lib/components/atoms/AdapterIcon.svelte';
	import { now as clockNow } from '#lib/clock.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { useAllAccountsUsage } from '#lib/queries/index.ts';
	import ResetSoonChip from './ResetSoonChip.svelte';
	import { countdown } from './usage-battery.logic.ts';
	import type { GaugeReading } from './usage-gauge.logic.ts';
	import { windowShort, type GaugeRow } from './usageGauge.svelte.ts';

	let { rows, onnavigate }: { rows: GaugeRow[]; onnavigate?: () => void } = $props();

	const now = $derived(clockNow(30_000));
	const usage = useAllAccountsUsage(() => true);
	const usageOf = (providerId: string) => (usage.data ?? []).filter((u) => u.account_id === providerId);
	const resetTitle = (r: GaugeReading) => {
		const ms = r.resetsAt ? Date.parse(r.resetsAt) - now : Number.NaN;
		return Number.isFinite(ms) ? m.usage_battery_resets_in({ time: countdown(ms) }) : undefined;
	};
</script>

<div class="detail">
	<ul class="rows">
		{#each rows as row (row.entry.providerId)}
			<li class="usage-row">
				<span class="who">
					<span class="account">
						<AdapterIcon provider={row.entry.provider} size={14} />
						<Text size="sm" truncate title={row.entry.accountName}>{row.entry.accountName}</Text>
					</span>
					<span class="resets"><ResetSoonChip rows={usageOf(row.entry.providerId)} {onnavigate} /></span>
				</span>
				<span class="vals">
					{#each row.readings as r (r.window)}
						<span class="reading" title={resetTitle(r)}>
							<Text size="xs" tone="muted">{windowShort(r.window)}</Text>
							<span class="meter" aria-hidden="true"><Progress value={r.pct} tone={r.tone} size="sm" /></span>
							<span class="pct"
								><Text size="sm" numeric tone={r.tone === 'ok' ? 'default' : r.tone}>{r.pct}%</Text></span
							>
						</span>
					{/each}
				</span>
			</li>
		{/each}
	</ul>
	<Link href="/accounts" onclick={onnavigate}>{m.usage_gauge_open_accounts()}</Link>
</div>

<style>
	.detail {
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
		min-width: 16rem;
		max-width: 100%;
	}
	.rows {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
	}
	/* Top-aligned: a badge wrapped under the name may run wider than its column,
	   into the empty space below the readings. */
	.usage-row {
		display: grid;
		grid-template-columns: minmax(5rem, 1fr) auto;
		align-items: start;
		column-gap: var(--sp-3);
	}
	.who {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sp-1) var(--sp-2);
		min-width: 0;
	}
	.account {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
		max-width: 100%;
	}
	/* The badge caps itself at 100% of its parent: without a parent sized to its
	   text, the pill stops at the name column and the text runs out of it. */
	.resets {
		display: flex;
		flex: none;
		width: max-content;
	}
	.resets:empty {
		display: none;
	}
	.vals {
		display: flex;
		flex-wrap: wrap;
		justify-content: flex-end;
		gap: var(--sp-1) var(--sp-4);
	}
	.reading {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-2);
	}
	.meter {
		display: block;
		width: 32px;
	}
	.pct {
		display: flex;
		justify-content: flex-end;
		min-width: 3.5ch;
	}
</style>
