import { formatTimestamp } from '@dorsk/tsumikit';
import { afterAll, expect, it } from 'vitest';
import type { AccountUsageEntry, LimitResetEntry, LimitResetStatus } from '#lib/queries/index.ts';
import {
	entryUrgency,
	limitResetClears,
	limitResetHint,
	limitResetLabel,
	limitResetTooltip,
	nextResetToExpire,
	resetChipText,
	resetChipTitle,
	resetExpiry,
	resetReason,
	resetRestores,
	resetsHref,
	resetSummary,
	resetTitle,
	resetUrgency,
	worstResetUrgency
} from './limit-reset';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 5) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

const HOUR = 3_600_000;
const DAY = 24 * HOUR;
const NOW = Date.parse('2026-12-02T00:00:00Z');
const at = (ms: number) => new Date(NOW + ms).toISOString();
const lists = <T>(of: readonly T[], max: number): T[][] =>
	max === 0 ? [[]] : [[], ...of.flatMap((x) => lists(of, max - 1).map((rest) => [x, ...rest]))];
const text = (...lines: (string | false | null)[]) => lines.filter(Boolean).join('\n');
const day = (iso: string) => `Expires ${formatTimestamp(iso, 'date')}`;
const back = (iso: string) => `Next available ${formatTimestamp(iso, 'datetime')}`;

const AT_LIMIT = 'Only when you hit a limit';
const NONE = 'No limit reset available right now';

// The hint of a status names every known reason in a fixed order, else says there is none; a grant
// (it has a limit rule or names windows) expires, anything else comes back. All field combinations.
it('says why a reset cannot be claimed', () => {
	const next = at(30 * DAY);
	for (const available of [true, false])
		for (const ineligible_reason of [null, '', 'tier'])
			for (const next_available_at of [null, next])
				for (const requires_limit of [undefined, false, true])
					for (const clears of [undefined, [], ['five_hour']])
						for (const title of [null, '', 'Gift']) {
							const s: LimitResetStatus = {
								kind: 'claude', available, title, credit_id: null, ineligible_reason,
								next_available_at, weekly_resets_at: null, requires_limit, clears
							};
							const grant = requires_limit !== undefined || clears?.length === 1;
							const why = text(
								ineligible_reason === 'tier' && 'Not available: tier',
								requires_limit === true && AT_LIMIT,
								next_available_at && (grant ? day(next) : back(next))
							);
							const hint = available ? '' : why || NONE;
							const label = title === 'Gift' ? 'Reset limit: Gift' : 'Reset limit';
							same(s, limitResetHint(s), hint);
							same(s, limitResetLabel(s), label);
							same(s, limitResetClears(s), clears?.length ? 'Refills 5h' : '');
							same(s, limitResetTooltip([], s), hint || label);
						}
	settle();
});

const entry = (extra: Partial<LimitResetEntry> = {}): LimitResetEntry => ({
	kind: 'claude', id: 'g', title: 'Gift', restores: [], expires_at: null, resets_left: null,
	requires_limit: null, usable: true, unusable_reason: null, ...extra
});

// The same for one listed entry: name, expiry and reason. All field combinations.
it('describes one entry', () => {
	for (const usable of [true, false])
		for (const unusable_reason of [null, 'paused'])
			for (const requires_limit of [null, false, true])
				for (const title of [null, '', 'Gift'])
					for (const id of ['g', 'juniper_tide'])
						for (const expires_at of [null, at(DAY)]) {
							const e = entry({ usable, unusable_reason, requires_limit, title, id, expires_at });
							const why = text(unusable_reason && 'Not available: paused', requires_limit === true && AT_LIMIT);
							same(e, resetReason(e), usable ? '' : why || NONE);
							same(e, resetTitle(e), title || (id === 'g' ? 'Reset limit' : 'Reset once the limit is reached'));
							same(e, resetExpiry(e), expires_at ? (id === 'g' ? day(expires_at) : back(expires_at)) : '');
						}
	settle();
});

// Each refilled window is named once, in the order first seen; every weekly window reads the same.
// All lists of up to three of five keys.
it('names the windows a claim refills', () => {
	const names = { five_hour: '5h', seven_day: 'Weekly', seven_day_opus: 'Weekly', my_seven_day: 'my_seven_day', odd: 'odd' };
	const keys = Object.keys(names) as (keyof typeof names)[];
	for (const restores of lists(keys, 3)) {
		const words = restores.map((k) => names[k]);
		const want = words.filter((w, i) => words.indexOf(w) === i).join(' + ');
		same(restores, resetRestores(entry({ restores })), want);
		same(restores, limitResetClears({ clears: restores } as unknown as LimitResetStatus), want && `Refills ${want}`);
	}
	settle();
});

const TIMES = [null, -1, 0, 1, DAY - 1, DAY, DAY + 1, 2 * DAY, 2 * DAY + 1, 7 * DAY, 7 * DAY + 1, 90 * DAY];
const urgency = (left: number | null, warn: number) =>
	left === null || left <= 0 || left > Math.max(1, warn) * DAY ? 'none' : left > DAY ? 'soon' : 'imminent';

// Red in the last day, amber within the warning days, else quiet; the at-limit program never expires.
// Both sides of every limit for 1, 2, 7 and 60 warning days, as the server's notice stages.
it('grades how close an expiry is', () => {
	for (const warn of [1, 2, 7, 60])
		for (const left of [...TIMES, 60 * DAY, 60 * DAY + 1]) {
			const expires_at = left === null ? null : at(left);
			same([warn, left], resetUrgency(left, warn), urgency(left, warn));
			same([warn, left], entryUrgency(entry({ expires_at }), NOW, warn), urgency(left, warn));
			same([warn, left], entryUrgency(entry({ id: 'juniper_tide', expires_at }), NOW, warn), 'none');
		}
	same('bad date', entryUrgency(entry({ expires_at: 'soon' }), NOW, 7), 'none');
	settle();
});

const row = (n: number, limit_resets: LimitResetEntry[]) =>
	({ account: `a${n}`, account_id: `p${n}`, limit_resets }) as unknown as AccountUsageEntry;
const POOL = [
	...TIMES.map((t, i) => entry({ id: `t${i}`, expires_at: t === null ? null : at(t), resets_left: [null, 0, 1, 3][i % 4] })),
	entry({ id: 'bad', expires_at: 'soon' }),
	entry({ id: 'juniper_tide', expires_at: at(HOUR) })
];
const claims = [1, 0, 0, 3, 1, 1, 1, 3, 1, 1, 1, 3, 1, 0];
const leftOf = (e: LimitResetEntry) => TIMES[POOL.indexOf(e)] ?? null;

// The summary of any rows counts the claims of the entries still open and names the one that expires
// first (an undated one only when no other is left, the earlier listed on a tie); the worst row
// decides the badge. All lists of up to three of fourteen entries, in one row and one row each.
it('sums up what can be claimed', () => {
	for (const list of lists(POOL, 3)) {
		const open = list.filter((e) => claims[POOL.indexOf(e)] > 0);
		const time = (e: LimitResetEntry) => leftOf(e) ?? Infinity;
		const first = open.find((e) => open.every((o) => time(e) <= time(o)));
		const left = first ? leftOf(first) : null;
		const want = first && {
			count: open.reduce((n, e) => n + claims[POOL.indexOf(e)], 0),
			id: first.id,
			left,
			urgency: urgency(left, 7)
		};
		for (const rows of [[row(0, list)], list.map((e, i) => row(i, [e]))]) {
			const s = resetSummary(rows, NOW, 7);
			const ids = list.map((e) => e.id);
			same(ids, s && { count: s.count, id: s.entry.id, left: s.msLeft, urgency: s.urgency }, want ?? null);
			same(ids, worstResetUrgency(rows, NOW, 7), want?.urgency ?? 'none');
			const n = first && rows.length > 1 ? list.indexOf(first) : 0;
			if (s) same(ids, resetsHref(s), `/accounts/a${n}/providers/p${n}/resets`);
		}
	}
	same('no rows', worstResetUrgency(null, NOW, 7), 'none');
	same('a row without a list', resetSummary([{} as AccountUsageEntry], NOW, 7), null);
	settle();
});

// The chip says how many and how long the first one lasts: whole days while quiet, a countdown once
// it warns. The tooltip adds what it is, what it refills, the date and the limit rule.
it('writes the chip and its tooltip', () => {
	const spans: [number | null, string | null][] = [
		[null, null], [5 * HOUR, '5h00'], [DAY, '1d 0h'], [2 * DAY + HOUR, '2d 1h'], [7 * DAY, '7d 0h'],
		[8.4 * DAY, '8d'], [8.5 * DAY, '9d'], [90 * DAY, '90d']
	];
	for (const [left, span] of spans)
		for (const resets_left of [1, 2])
			for (const requires_limit of [null, true])
				for (const restores of [[], ['five_hour']]) {
					const expires_at = left === null ? null : at(left);
					const s = resetSummary([row(0, [entry({ expires_at, resets_left, requires_limit, restores })])], NOW, 7);
					if (!s) throw new Error('nothing to claim');
					const count = resets_left === 1 ? '1 reset' : '2 resets';
					same([left, count], resetChipText(s), span ? `${count} · ${span}` : count);
					const time = span && (resets_left === 1 ? `reset expires in ${span}` : `${count} · next expires in ${span}`);
					same([left, count, requires_limit, restores], resetChipTitle(s), text(
						'Gift',
						restores.length > 0 && 'Refills 5h',
						time,
						expires_at && day(expires_at),
						requires_limit && AT_LIMIT,
						!span && resets_left === 2 && count
					));
				}
	settle();
});

// The button's tooltip names the entry that expires first (a dated one before an undated, the first
// listed when none is dated), how many more there are, then why none can be claimed. The at-limit
// program is named only when it is alone, by when it comes back. Up to three entries of seven,
// two that expire together, the program with and without a date.
it('writes the button tooltip', () => {
	const some = [null, DAY, 2 * DAY, 90 * DAY, HOUR, null, DAY].map((t, i) =>
		entry({ id: i === 4 || i === 5 ? 'juniper_tide' : `e${i}`, title: `T${i}`, expires_at: t ? at(t) : null }));
	const ranks = [4, 1, 2, 3, 5, 5, 1];
	for (const list of lists(some, 3)) {
		const rank = (e: LimitResetEntry) => ranks[some.indexOf(e)];
		const next = list.find((e) => list.every((o) => rank(e) <= rank(o))) ?? null;
		same(list, nextResetToExpire(list), next);
		const named = next && text(
			next.expires_at ? `${next.title}: ${next.id === 'juniper_tide' ? back(next.expires_at) : day(next.expires_at)}` : next.title,
			list.length > 1 && `+${list.length - 1} more`
		);
		const status = { available: false, title: null, ineligible_reason: 'x' } as LimitResetStatus;
		same(list, limitResetTooltip(list, null), named ?? '');
		same(list, limitResetTooltip(list, { ...status, available: true }), named ?? 'Reset limit');
		same(list, limitResetTooltip(list, status), text(named, 'Not available: x'));
	}
	settle();
});
