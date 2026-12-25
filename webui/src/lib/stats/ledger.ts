import type { AccountLedgerRow } from '@bindings/AccountLedgerRow';
import type { AccountLedgerTotal } from '@bindings/AccountLedgerTotal';
import type { AccountUsageLedger } from '@bindings/AccountUsageLedger';

export interface LedgerFilter {
	account?: string;
	window?: string;
}

export const ledgerRows = (ledger: AccountUsageLedger | undefined, by: LedgerFilter) =>
	(ledger?.rows ?? []).filter(
		(r) => (!by.account || r.account_id === by.account) && (!by.window || r.window_key === by.window)
	);

const sameWindow = (a: { account_id: string; window_key: string }, b: typeof a) =>
	a.account_id === b.account_id && a.window_key === b.window_key;

/** One credential's losses: what its latest reset cost, and the whole range. */
export interface AccountLoss {
	account_id: string;
	name: string;
	emoji: string | null;
	provider: string;
	/** The newest reset that was used at all: weekly where there is one, a week
	 *  weighs more than five hours. `null` when the account sat idle. */
	last: AccountLedgerRow | null;
	totals: AccountLedgerTotal[];
}

/** Per account, never across accounts: an unused spare one says nothing about
 *  the one in use. */
export function accountLosses(ledger: AccountUsageLedger | undefined): AccountLoss[] {
	const out = new Map<string, AccountLoss>();
	for (const r of ledger?.rows ?? []) {
		let loss = out.get(r.account_id);
		if (!loss) {
			loss = {
				account_id: r.account_id,
				name: r.account_name,
				emoji: r.account_emoji,
				provider: r.provider,
				last: null,
				totals: []
			};
			out.set(r.account_id, loss);
		}
		if (r.idle) continue;
		const better = loss.last?.window_key !== 'weekly_all' && r.window_key === 'weekly_all';
		if (!loss.last || better) loss.last = r;
	}
	for (const t of ledger?.totals ?? []) {
		const loss = out.get(t.account_id);
		if (loss && !loss.totals.some((x) => sameWindow(x, t))) loss.totals.push(t);
	}
	return [...out.values()].sort((a, b) => a.name.localeCompare(b.name) || a.provider.localeCompare(b.provider));
}

/** Distinct values for a filter, in the order they first appear. */
export const distinct = <T, K>(items: readonly T[], key: (item: T) => K): T[] => {
	const seen = new Set<K>();
	return items.filter((i) => !seen.has(key(i)) && !!seen.add(key(i)));
};
