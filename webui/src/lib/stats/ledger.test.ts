import type { AccountLedgerRow } from '@bindings/AccountLedgerRow';
import { describe, expect, it } from 'vitest';
import { accountLosses, distinct, ledgerRows } from './ledger.ts';

const row = (over: Partial<AccountLedgerRow>): AccountLedgerRow => ({
	account_id: 'p1',
	account_name: 'personal',
	account_emoji: null,
	provider: 'anthropic',
	window_key: 'session',
	window_label: '5h',
	resets_at: '2026-12-24T11:00:00Z',
	final_utilization: 60,
	unused_pct: 40,
	unused_capacity_hours: 2,
	amount_usd: null,
	sampling_gap: false,
	idle: false,
	...over
});
const total = (account_id: string, window_key: string) => ({
	account_id,
	account_name: account_id,
	window_key,
	closes: 3,
	unused_pct_mean: 20,
	unused_capacity_hours: 4,
	idle_closes: 1
});

const ledger = {
	rows: [
		row({ resets_at: '2026-12-24T11:00:00Z' }),
		row({ account_id: 'w1', account_name: 'work', idle: true, unused_pct: 100 }),
		row({ window_key: 'weekly_all', resets_at: '2026-12-23T11:00:00Z', unused_pct: 6 }),
		row({ window_key: 'weekly_all', resets_at: '2026-12-16T11:00:00Z', unused_pct: 50 })
	],
	totals: [total('p1', 'session'), total('p1', 'weekly_all'), total('w1', 'session')]
};

describe('what each account left unused', () => {
	it('tells the latest weekly loss, not a newer five-hour one', () => {
		const [personal] = accountLosses(ledger);
		expect(personal.last).toMatchObject({ window_key: 'weekly_all', unused_pct: 6 });
		expect(personal.totals.map((t) => t.window_key)).toEqual(['session', 'weekly_all']);
	});

	it('keeps an idle account apart, without a loss of 100 %', () => {
		const work = accountLosses(ledger)[1];
		expect(work).toMatchObject({ name: 'work', last: null });
		expect(work.totals).toHaveLength(1);
	});

	it('filters by account and by window', () => {
		expect(ledgerRows(ledger, {})).toHaveLength(4);
		expect(ledgerRows(ledger, { account: 'w1' })).toHaveLength(1);
		expect(ledgerRows(ledger, { account: 'p1', window: 'weekly_all' })).toHaveLength(2);
		expect(ledgerRows(undefined, {})).toEqual([]);
	});

	it('offers each window once', () => {
		expect(distinct(ledger.rows, (r) => r.window_key).map((r) => r.window_key)).toEqual(['session', 'weekly_all']);
	});
});
