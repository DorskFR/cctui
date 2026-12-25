import { afterAll, expect, it } from 'vitest';
import type { AccountUsageEntry, OAuthAccount, UsagePace, UsageWindow } from '#lib/queries/index.ts';
import {
	barPct,
	batteryEntries,
	capsOf,
	countdown,
	entryReadings,
	gaugeTone,
	headlinePct,
	paceState,
	patchUsageEntries,
	wallInMs,
	worstReading,
	type BatteryEntry,
	type GaugeReading,
	type PushedUsage
} from './accounts';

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

const lists = <T>(of: readonly T[], max: number): T[][] =>
	max === 0 ? [[]] : [[], ...of.flatMap((x) => lists(of, max - 1).map((rest) => [x, ...rest]))];
const win = (key: string, utilization: number) => ({ key, utilization }) as UsageWindow;
const pace = (ratio: number, projected_wall_at?: string | null) => ({ ratio, projected_wall_at }) as UsagePace;

// The bar shows whole percents within 0 to 100. Every tenth of a percent from -1 to 121, and what is
// no number.
it('fills the bar by what is used', () => {
	for (let tenths = -10; tenths <= 1210; tenths++) {
		const used = tenths / 10;
		same(used, barPct(win('x', used)), Math.min(100, Math.max(0, Math.floor((tenths + 5) / 10))));
	}
	for (const none of [null, NaN, Infinity]) {
		same(none, barPct(none === null ? null : win('x', none)), null);
	}
	settle();
});

// A fifth slower or faster than even is still even. Every hundredth from 0 to 3.
it('grades the pace', () => {
	for (let c = 0; c <= 300; c++) same(c, paceState(pace(c / 100)), c < 80 ? 'leaf' : c <= 120 ? 'neutral' : 'flame');
	for (const none of [null, undefined, pace(NaN), pace(Infinity)]) same(none, paceState(none), null);
	settle();
});

// The wall counts only when it comes before the reset, and one already passed is zero away. All
// orders of wall, reset and now on five instants, with absent and unreadable times.
it('says how far the wall is', () => {
	const iso = (n: number) => new Date(n).toISOString();
	const times: [string | null | undefined, number][] = [
		...[1000, 2000, 3000, 4000, 5000].map((n): [string, number] => [iso(n), n]),
		[null, NaN], [undefined, NaN], ['', NaN], ['soon', NaN]
	];
	for (const [wall, w] of times)
		for (const [reset, r] of times)
			for (const now of [0, 1000, 2000, 2500, 6000])
				same([wall, reset, now], wallInMs(pace(1, wall), reset, now), w < r ? (w > now ? w - now : 0) : null);
	same('no pace', wallInMs(null, iso(5000), 0), null);
	settle();
});

// To the nearest minute, in at most two units. Both halves of every minute of three days.
it('counts down', () => {
	for (let minutes = 0; minutes < 4320; minutes++) {
		const hours = Math.floor(minutes / 60);
		const long =
			minutes < 60 ? `${minutes} min`
			: minutes < 1440 ? `${hours}h${minutes % 60 < 10 ? '0' : ''}${minutes % 60}`
			: `${Math.floor(hours / 24)}d ${hours % 24}h`;
		for (const ms of [minutes * 60_000 - 30_000, minutes * 60_000 + 29_999]) {
			cases++;
			if (countdown(ms) !== long) same(ms, countdown(ms), long);
		}
	}
	same('past', countdown(-90_000), '0 min');
	settle();
});

// One battery per provider with windows, pinned ones or all. All lists of up to three windows of seven.
it('picks the windows a battery shows', () => {
	const pool = [
		win('session', 30), win('session', NaN), win('weekly_all', 60), win('weekly_all', NaN),
		win('usd_5h', 0), win('weekly_model:x', 60.4), win('weekly_model:x', 130)
	];
	for (const windows of lists(pool, 3)) {
		const first = (key: string) => windows.find((w) => w.key === key) ?? null;
		const session = first('session');
		const row = { account_id: 'p', provider: 'openai', account: 'a', account_name: 'n', windows } as AccountUsageEntry;
		const shown = {
			providerId: 'p', provider: 'openai', account: 'a', accountName: 'n',
			bars: { fiveHour: session, weekly: first('weekly_all') }, windows
		};
		for (const header_pin of [true, false])
			for (const which of [undefined, 'pinned', 'all'] as const)
				same([windows, header_pin, which], batteryEntries([{ ...row, header_pin }], which),
					windows.length > 0 && (header_pin || which === 'all') ? [shown] : []);
	}
	for (const none of [null, undefined, []]) same(none, batteryEntries(none), []);
	settle();
});

// A push replaces the usage of its own credential and nothing else, and leaves the list as it is when
// the credential is not in it. All lists of up to three of three credentials.
it('takes a pushed reading', () => {
	const row = (id: string) => ({ account_id: id, account_name: `name ${id}`, age_secs: 90, windows: [] }) as unknown as AccountUsageEntry;
	const push = { account_id: 'nil', age_secs: 0, windows: [win('session', 5)] } as unknown as PushedUsage;
	for (const ids of lists(['a', 'b', 'c'], 3)) {
		const old = ids.map(row);
		const got = patchUsageEntries(old, 'b', push);
		same(ids, got, ids.map((id) => (id === 'b' ? { ...row(id), age_secs: 0, windows: push.windows } : row(id))));
		same(ids, got === old, !ids.includes('b'));
	}
	same('nothing cached', patchUsageEntries(undefined, 'b', push), undefined);
	settle();
});

const toneAt = (pct: number, warnFrom: number) => (pct > 99 ? 'danger' : pct < warnFrom ? 'ok' : 'warn');

// Full is danger, from the cap on (80 without one) a warning. Every percent against eight caps.
it('grades one window', () => {
	for (let pct = 0; pct <= 100; pct++)
		for (const cap of [null, 0, 1, 50, 79, 80, 99, 100])
			same([pct, cap], gaugeTone(pct, cap), toneAt(pct, cap === null ? 80 : cap));
	settle();
});

// A provider reads as its 5h then its weekly window, each against its own cap, and a window without a
// number is left out. Every pair of six windows and three caps.
it('reads both windows of a provider', () => {
	const used: [number | null, number | null][] = [[null, null], [NaN, null], [0, 0], [49.5, 50], [79.4, 79], [120, 100]];
	const win = (u: number | null, resets_at?: string) => (u === null ? null : ({ utilization: u, resets_at }) as UsageWindow);
	for (const [five, fivePct] of used)
		for (const [week, weekPct] of used)
			for (const fiveCap of [null, 0, 50])
				for (const weekCap of [null, 0, 50]) {
					const e = { providerId: 'p', bars: { fiveHour: win(five, 'later'), weekly: win(week) } } as BatteryEntry;
					const caps = { session: fiveCap, weekly_all: weekCap };
					same([five, week, fiveCap, weekCap], entryReadings(e, (id, w) => (id === 'p' ? caps[w] : 1)), [
						...(fivePct === null ? [] : [{ window: 'session', pct: fivePct, tone: toneAt(fivePct, fiveCap ?? 80), resetsAt: 'later' }]),
						...(weekPct === null ? [] : [{ window: 'weekly_all', pct: weekPct, tone: toneAt(weekPct, weekCap ?? 80), resetsAt: null }])
					]);
				}
	settle();
});

// The worst is the most severe tone, then the fullest, then the first listed. All lists of up to four
// of six readings, in every order.
it('finds the worst window', () => {
	const ranked = [
		['ok', 10], ['ok', 70], ['warn', 5], ['warn', 60], ['danger', 100], ['danger', 100]
	].map(([tone, pct], i) => ({ tone, pct, window: i % 2 ? 'session' : 'weekly_all', resetsAt: `${i}` }) as GaugeReading);
	const rank = (r: GaugeReading) => Math.min(4, ranked.indexOf(r));
	const walk = (list: GaugeReading[]) => {
		const top = Math.max(...list.map(rank));
		same(list, worstReading(list), list.find((r) => rank(r) === top) ?? null);
		if (list.length < 4) for (const r of ranked) walk([...list, r]);
	};
	walk([]);
	settle();
});

// The pickers say what the header says: over the cap beats fuller, a provider with neither a 5h nor a
// weekly window reads as its fullest, and one with a spend alone has no number. All lists of up to three windows of six, with and without a cap.
it('gives a credential one number', () => {
	const pool = [
		win('session', 30), win('session', 85), win('weekly_all', 60), win('weekly_all', NaN),
		win('weekly_model:x', 95), { ...win('usd_5h', 0), kind: 'usd' }
	];
	for (const windows of lists(pool, 3))
		for (const cap of [null, 20, 90]) {
			const first = (key: string) => windows.find((w) => w.key === key)?.utilization ?? NaN;
			const [five, week] = [first('session'), first('weekly_all')];
			const quota = [five, week].filter((u) => !Number.isNaN(u));
			const rest = windows.filter((w) => w.kind !== 'usd').map((w) => w.utilization).filter((u) => !Number.isNaN(u));
			const fiveWarns = five >= (cap ?? 80);
			const want = fiveWarns ? five : quota.length > 0 ? Math.max(...quota) : rest.length > 0 ? Math.round(Math.max(...rest)) : null;
			same([windows, cap], headlinePct(windows, (id, w) => (id === 'p' && w === 'session' ? cap : null), 'p'), want);
		}
	settle();
});

it('finds the cap of a credential', () => {
	const accounts = [
		{ providers: [{ id: 'a', soft_limits: null }, { id: 'b', soft_limits: { session: { cap_pct: 40 } } }] },
		{ providers: [{ id: 'c', soft_limits: { weekly_all: { cap_pct: 0 } } }] }
	] as unknown as OAuthAccount[];
	for (const [id, window, cap] of [
		['a', 'session', null], ['b', 'session', 40], ['b', 'weekly_all', null], ['c', 'weekly_all', 0], ['d', 'session', null]
	] as const) same([id, window], capsOf(accounts)(id, window), cap);
	same('not loaded', capsOf(undefined)('a', 'session'), null);
	settle();
});
