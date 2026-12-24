import { afterAll, expect, it } from 'vitest';
import type { AccountUsageEntry, UsagePace, UsageWindow } from '#lib/queries/index.ts';
import {
	barPct,
	batteryEntries,
	countdown,
	headlinePct,
	headroomTone,
	paceState,
	patchUsageEntries,
	wallInMs,
	type PushedUsage
} from './usage-battery.logic';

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

// Under half used is fine, from half to under four fifths a warning, then danger; the bar shows whole
// percents within 0 to 100. Every tenth of a percent from -1 to 121, and what is no number.
it('colours and fills the bar by what is used', () => {
	for (let tenths = -10; tenths <= 1210; tenths++) {
		const used = tenths / 10;
		same(used, headroomTone(used), tenths < 500 ? 'ok' : tenths < 800 ? 'warn' : 'danger');
		same(used, barPct(win('x', used)), Math.min(100, Math.max(0, Math.floor((tenths + 5) / 10))));
	}
	for (const none of [null, NaN, Infinity]) {
		same(none, headroomTone(none), 'unknown');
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

// One number stands for a provider: its 5h window when it has one, else the fullest. One battery per
// provider with windows, pinned ones or all. All lists of up to three windows of seven.
it('picks the windows a battery shows', () => {
	const pool = [
		win('session', 30), win('session', NaN), win('weekly_all', 60), win('weekly_all', NaN),
		win('usd_5h', 0), win('weekly_model:x', 60.4), win('weekly_model:x', 130)
	];
	for (const windows of lists(pool, 3)) {
		const first = (key: string) => windows.find((w) => w.key === key) ?? null;
		const session = first('session');
		const known = windows.map((w) => w.utilization).filter((u) => !Number.isNaN(u));
		const want = session ? [session.utilization] : known;
		same(windows, headlinePct(windows), want.length && !Number.isNaN(want[0]) ? Math.min(100, Math.round(Math.max(...want))) : null);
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
