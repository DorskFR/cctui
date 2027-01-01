<script lang="ts">
	import { Link, Progress, Text } from '@dorsk/tsumikit';
	import AdapterIcon from '#lib/components/atoms/AdapterIcon.svelte';
	import { now as clockNow } from '#lib/clock.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import ResetSoonChip from './ResetSoonChip.svelte';
	import { countdown, type GaugeReading, type GaugeWindow } from '#lib/stats/accounts.ts';
	import { windowShort, type GaugeRow } from '#lib/stats/accounts.svelte.ts';

	let { rows, onnavigate }: { rows: GaugeRow[]; onnavigate?: () => void } = $props();

	const WINDOWS: GaugeWindow[] = ['session', 'weekly_all'];

	const now = $derived(clockNow(30_000));
	const resetTitle = (r: GaugeReading) => {
		const ms = r.resetsAt ? Date.parse(r.resetsAt) - now : Number.NaN;
		return Number.isFinite(ms) ? m.usage_battery_resets_in({ time: countdown(ms) }) : undefined;
	};
</script>

<div class="detail">
	<ul class="rows">
		{#each rows as row (row.entry.providerId)}
			<li class="usage-row">
				<AdapterIcon provider={row.entry.provider} size={14} />
				<span class="who">
					<Text size="sm" truncate title={row.entry.accountName}>{row.entry.accountName}</Text>
					<ResetSoonChip rows={row.usage} quiet {onnavigate} />
				</span>
				{#each WINDOWS as window (window)}
					{@const r = row.readings.find((x) => x.window === window)}
					<span class="reading" title={r && resetTitle(r)}>
						{#if r}
							<Text size="xs" tone="muted">{windowShort(r.window)}</Text>
							<span class="meter" aria-hidden="true"><Progress value={r.pct} tone={r.tone} size="sm" /></span>
							<span class="pct"
								><Text size="sm" numeric tone={r.tone === 'ok' ? 'default' : r.tone}>{r.pct}%</Text></span
							>
						{/if}
					</span>
				{/each}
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
	/* One grid for all rows: the readings line up whatever a row holds. */
	.rows {
		list-style: none;
		margin: 0;
		padding: 0;
		display: grid;
		grid-template-columns: auto minmax(3rem, 1fr) auto auto;
		align-items: center;
		gap: var(--sp-2) var(--sp-3);
	}
	@media (max-width: 40rem) {
		.rows {
			column-gap: var(--sp-2);
		}
	}
	.usage-row {
		display: grid;
		grid-template-columns: subgrid;
		grid-column: 1 / -1;
		align-items: center;
	}
	.who,
	.reading {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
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
