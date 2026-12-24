<script lang="ts">
	import type { AccountLedgerRow } from '@bindings/AccountLedgerRow';
	import { Card, Cluster, DataTable, Select, Stack, Text, type Column } from '@dorsk/tsumikit';
	import { providerLabel } from '#lib/providers.ts';
	import { useUsageLedger } from '#lib/queries/index.ts';
	import { accountLosses, distinct, ledgerRows } from '#lib/stats/ledger.ts';
	import { windowLabelFromKey } from '#lib/components/molecules/usage-windows.ts';
	import { usd } from '#lib/format.ts';
	import { getLocale } from '#lib/paraglide/runtime.js';
	import { m } from '#lib/paraglide/messages.js';

	const weekAgo = new Date(Date.now() - 7 * 24 * 3600_000).toISOString();
	const ledger = useUsageLedger(() => weekAgo);

	let account = $state('');
	let window = $state('');
	const all = $derived(ledger.data?.rows ?? []);
	const losses = $derived(accountLosses(ledger.data));
	const windows = $derived(distinct(all, (r) => r.window_key));
	const rows = $derived(ledgerRows(ledger.data, { account, window }));

	const when = (iso: string) =>
		new Date(iso).toLocaleString(getLocale(), { weekday: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
	const hours = (h: number) =>
		m.stats_ledger_hours({ hours: h.toLocaleString(getLocale(), { maximumFractionDigits: h < 10 ? 1 : 0 }) });
	/** Two credentials of one account differ by provider only. */
	const accountName = (r: { account_name: string; account_emoji: string | null; provider: string }) =>
		`${r.account_emoji ?? ''} ${r.account_name} · ${providerLabel(r.provider)}`.trim();

	const columns: Column<AccountLedgerRow>[] = $derived([
		{ key: 'resets_at', label: m.stats_ledger_reset(), get: (r) => when(r.resets_at), sortable: true, sortValue: (r) => r.resets_at, nowrap: true },
		{ key: 'unused_pct', label: m.stats_ledger_unused(), sortable: true, sortValue: (r) => r.unused_pct, nowrap: true },
		{ key: 'window_key', label: m.home_windows_col_window(), get: (r) => windowLabelFromKey(r.window_key), sortable: true, nowrap: true },
		{ key: 'account_name', label: m.stats_ledger_account(), get: accountName, sortable: true, truncate: true },
		{ key: 'final_utilization', label: m.stats_ledger_used(), align: 'right', get: (r) => `${r.sampling_gap ? '≥ ' : ''}${Math.round(r.final_utilization)}%`, sortable: true, sortValue: (r) => r.final_utilization, hideBelow: 'sm' }
	]);
</script>

{#snippet unused(r: AccountLedgerRow)}
	<Text size="sm" numeric nowrap>{Math.round(r.unused_pct)}%</Text>
	{#if r.idle}
		<Text size="xs" tone="faint" nowrap>{m.stats_ledger_idle()}</Text>
	{:else if r.amount_usd !== null}
		<Text size="xs" tone="faint" numeric nowrap>{m.stats_ledger_spent({ amount: usd(r.amount_usd) })}</Text>
	{:else if r.unused_capacity_hours !== null}
		<Text size="xs" tone="faint" numeric nowrap>≈ {hours(r.unused_capacity_hours)}</Text>
	{/if}
{/snippet}

{#if all.length > 0}
	<Card data-journey="quota-ledger">
		<Stack gap="var(--sp-3)">
			<Cluster gap="var(--sp-3)" align="center">
				<Text size="sm" weight="semibold">{m.stats_ledger_title()}</Text>
				<span class="pick account"><Select bind:value={account} aria-label={m.stats_ledger_account()}>
					<option value="">{m.stats_ledger_all_accounts()}</option>
					{#each losses as l (l.account_id)}
						<option value={l.account_id}>{accountName({ account_name: l.name, account_emoji: l.emoji, provider: l.provider })}</option>
					{/each}
				</Select></span>
				<span class="pick"><Select bind:value={window} aria-label={m.home_windows_col_window()}>
					<option value="">{m.stats_ledger_all_windows()}</option>
					{#each windows as w (w.window_key)}
						<option value={w.window_key}>{windowLabelFromKey(w.window_key)}</option>
					{/each}
				</Select></span>
			</Cluster>

			<ul class="totals">
				{#each losses.filter((l) => !account || l.account_id === account) as l (l.account_id)}
					<li>
						<Text size="xs">{accountName({ account_name: l.name, account_emoji: l.emoji, provider: l.provider })}</Text>
						{#each l.totals.filter((t) => !window || t.window_key === window) as t (t.window_key)}
							<Text size="xs" tone="muted" numeric>
								{t.unused_pct_mean === null
									? m.stats_ledger_total_idle({ window: windowLabelFromKey(t.window_key) })
									: m.stats_ledger_total({
											window: windowLabelFromKey(t.window_key),
											pct: Math.round(t.unused_pct_mean),
											used: t.closes - t.idle_closes,
											closes: t.closes
										})}{t.unused_capacity_hours ? ` ≈ ${hours(t.unused_capacity_hours)}` : ''}
							</Text>
						{/each}
					</li>
				{/each}
			</ul>

			<DataTable
				{columns}
				{rows}
				rowKey={(r) => `${r.account_id} ${r.window_key} ${r.resets_at}`}
				size="sm"
				stickyHeader
				style="max-height: 22rem"
				rowClass={(r) => (r.idle ? 'row-dim' : undefined)}
				cellSnippets={{ unused_pct: unused }}
				empty={m.stats_ledger_none()}
			/>
		</Stack>
	</Card>
{/if}

<style>
	.pick {
		width: 9rem;
	}
	.pick.account {
		width: 13rem;
		margin-left: auto;
	}
	@media (max-width: 40rem) {
		.pick,
		.pick.account {
			flex: 1 1 8rem;
			min-width: 0;
			margin-left: 0;
		}
	}
	.totals {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
	}
	.totals li {
		display: flex;
		flex-wrap: wrap;
		column-gap: var(--sp-3);
	}
</style>
