import { afterAll, expect, it } from 'vitest';
import type { UsageWindow } from '#lib/queries/index.ts';
import type { BatteryEntry } from './usage-battery.logic.ts';
import { entryReadings, gaugeTone, worstReading, type GaugeReading } from './usage-gauge.logic';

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
