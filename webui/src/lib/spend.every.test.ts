import { execFileSync } from 'node:child_process';
import { afterAll, expect, it } from 'vitest';
import { fillDaily, hasLangfuseCost, langfuseCostLabel, modelSpend, spendSince, spendTotals, type SessionSpend } from './spend';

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

/** Model as reported, and the row it is booked on. */
const MODELS: [string | null, string][] = [[null, 'unknown'], [' ', 'unknown'], ['claude-opus-5-6', 'opus'], [' claude-opus-5[1m]', 'opus'], ['claude-haiku-5-5', 'haiku']];
const WINDOWS = { monthMs: 10, weekMs: 20, todayMs: 30 };

// A session's whole cost counts in every window that starts at or before its registration, on the
// row of its model family; without a registration it counts in none. The month's biggest row comes
// first, then by name, and rows without cost are left out. All lists of up to three of some
// twenty sessions: five models, costs 0, 1 and 2, times on both sides of each window.
it('books the cost of sessions', () => {
	const times = [null, 9, 10, 19, 20, 29, 30];
	const pool = MODELS.flatMap(([model, row], i) =>
		times.flatMap((registeredAtMs, t) => (i + t) % 2 && registeredAtMs !== 10 ? [] : [{ s: { model, registeredAtMs, costUsd: t === 3 ? 0 : 1 << (i % 2), tokens: 1 }, row }])
	);
	const sum = (list: typeof pool, from: number) =>
		list.reduce((n, { s }) => (s.registeredAtMs !== null && s.registeredAtMs >= from ? n + s.costUsd : n), 0);
	const walk = (list: typeof pool) => {
		const sessions: SessionSpend[] = list.map((x) => x.s);
		for (const from of [10, 20, 30]) same(sessions, spendSince(sessions, from), sum(list, from));
		const rows = ['haiku', 'opus', 'unknown']
			.map((model) => {
				const mine = list.filter((x) => x.row === model);
				return { model, today: sum(mine, 30), week: sum(mine, 20), month: sum(mine, 10) };
			})
			.filter((r) => r.month > 0)
			.sort((a, b) => b.month - a.month);
		const got = modelSpend(sessions, WINDOWS);
		same(sessions, got, rows);
		same(sessions, spendTotals(got), { model: 'total', today: sum(list, 30), week: sum(list, 20), month: sum(list, 10) });
		if (list.length < 3) for (const x of pool) walk([...list, x]);
	};
	walk([]);
	settle();
});

// One number a day, oldest first, ending on the last day, zero where none was reported. Every set of
// reported days among five, for 0 to 4 days.
it('fills the days without a reading', () => {
	const DAY = 86_400_000;
	for (let set = 0; set < 32; set++)
		for (let days = 0; days <= 4; days++) {
			const has = [0, 1, 2, 3, 4].filter((d) => set & (1 << d));
			const points = [...has].reverse().map((d) => ({ dayMs: d * DAY, tokens: d + 1 }));
			const want = [0, 1, 2, 3].slice(4 - days).map((d) => (has.includes(d) ? d + 1 : 0));
			same([has, days], fillDaily(points, days, 3 * DAY), want);
		}
	settle();
});

// Local days, also where one has 23 or 25 hours: every day of a year where the clocks change, in a
// process of its own, as a test thread cannot change its zone.
it('fills by the calendar', () => {
	const program = `
		const fillDaily = ${fillDaily.toString()};
		const wrong = [];
		for (let d = 1; d <= 365; d++) {
			const at = (back) => new Date(2026, 0, d - back).getTime();
			const points = [6, 5, 4, 3, 2, 1, 0].map((back) => ({ dayMs: at(back), tokens: back + 1 }));
			if (fillDaily(points, 7, at(0)).join() !== '7,6,5,4,3,2,1') wrong.push(d);
		}
		console.log(JSON.stringify(wrong));`;
	const out = execFileSync(process.execPath, ['-e', program], { env: { TZ: 'Europe/Paris' }, encoding: 'utf8' });
	same('Europe/Paris', JSON.parse(out), []);
	settle();
});

// Cents from a dollar on, a third digit below; no line without a trace.
it('writes the traced cost', () => {
	const table: [number, string][] = [
		[0, '$0.000'], [0.0004, '$0.000'], [0.0126, '$0.013'], [0.999, '$0.999'], [1, '$1.00'], [1.236, '$1.24'], [120, '$120.00'],
		[NaN, '$0.000'], [Infinity, '$0.000']
	];
	for (const [cost, label] of table) same(cost, langfuseCostLabel(cost), label);
	for (const n of [0, 1, 2]) same(n, hasLangfuseCost({ trace_count: n }), n > 0);
	for (const none of [null, undefined]) same(none, hasLangfuseCost(none), false);
	settle();
});
