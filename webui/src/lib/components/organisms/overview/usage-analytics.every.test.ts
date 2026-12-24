import { execFileSync } from 'node:child_process';
import { afterAll, expect, it } from 'vitest';
import type { HeatmapCell } from '@bindings/HeatmapCell';
import type { ModelUsage } from '@bindings/ModelUsage';
import type { UsageBucket } from '@bindings/UsageBucket';
import {
	axisLabel,
	axisTicks,
	bucketLabel,
	bucketTotal,
	buildHeatGrid,
	fillBuckets,
	hasUsage,
	peakBucket,
	peakBucketTotal,
	rangeCost,
	rankModels
} from './usage-analytics';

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

const row = (at: number, n: number): UsageBucket =>
	({ bucket: new Date(at).toISOString(), input: n, output: 2 * n, cache_read: 3 * n, cache_creation: 4 * n, cost_usd: n }) as UsageBucket;

// One bar per hour or local day up to now, oldest first, and every row the server sends for the range
// lands on its own bar, also when the clocks changed within the range. Every range, on every day of a
// year, in three time zones, each in a process of its own: a test thread cannot change its zone. The
// server's rows start at the full hour or at local midnight.
it('puts every row on its bar', () => {
	const program = `
		const { RANGES, fillBuckets } = await import(${JSON.stringify(new URL('./usage-analytics.ts', import.meta.url).href)});
		const wrong = [];
		let cases = 0;
		for (let d = 1; d <= 365; d++)
			for (const { days, granularity } of RANGES) {
				const now = new Date(2026, 0, d, 13, 30);
				const count = granularity === 'hour' ? 24 * days : days;
				const starts = Array.from({ length: count }, (_, i) => count - 1 - i).map((back) =>
					granularity === 'hour' ? Math.floor(now.getTime() / 3600000 - back) * 3600000 : new Date(2026, 0, d - back).getTime());
				const rows = starts.map((at, i) => ({ bucket: new Date(at).toISOString(), input: i + 1 }));
				const bars = fillBuckets(rows, days, granularity, now);
				cases++;
				if (bars.length !== count || bars.some((b, i) => b.ms !== starts[i] || b.input !== i + 1)) wrong.push([now.toISOString(), days, bars.map((b) => b.input).join()]);
			}
		console.log(JSON.stringify({ zone: Intl.DateTimeFormat().resolvedOptions().timeZone, cases, wrong: wrong.slice(0, 3) }));`;
	for (const zone of ['UTC', 'Europe/Paris', 'America/New_York']) {
		const out = execFileSync(process.execPath, ['--input-type=module', '-e', program], { env: { TZ: zone }, encoding: 'utf8' });
		same(zone, JSON.parse(out), { zone, cases: 1095, wrong: [] });
		cases += 1094;
	}
	settle();
});

// A bar without a row is zero and a cost that is no positive number is none; the peak is the highest
// bar, the first of equals. Every set of rows on three days.
it('fills, sums and finds the peak', () => {
	const now = new Date(2026, 5, 15, 12);
	const at = [13, 14, 15].map((d) => new Date(2026, 5, d).getTime());
	const values = [null, 0, 1, 2];
	for (const x of values)
		for (const y of values)
			for (const z of values) {
				const set = [x, y, z];
				const bars = fillBuckets(set.flatMap((n, i) => (n === null ? [] : [row(at[i], n)])), 3, 'day', now);
				const n = set.map((v) => v ?? 0);
				const top = Math.max(...n);
				same(set, bars, n.map((v, i) => ({ ms: at[i], input: v, output: 2 * v, cache_read: 3 * v, cache_creation: 4 * v, cost_usd: v })));
				same(set, bars.map(bucketTotal), n.map((v) => 6 * v));
				same(set, [rangeCost(bars), peakBucketTotal(bars), peakBucket(bars)?.ms], [n[0] + n[1] + n[2], 6 * top || 1, at[n.indexOf(top)]]);
			}
	for (const cost_usd of [undefined, NaN, Infinity, -1]) same(cost_usd, rangeCost(fillBuckets([{ ...row(at[2], 1), cost_usd } as UsageBucket], 3, 'day', now)), 0);
	same('no bars', [peakBucketTotal([]), peakBucket([]) ?? null, rangeCost([])], [1, null, 0]);
	settle();
});

// The newest bar is always labelled and the oldest whenever both fit; labels are evenly spaced from
// the newest, stay inside, keep their distance, and one step finer would not. Every range at widths
// from 20 to 1600.
it('spaces the labels', () => {
	const steps = { hour: [1, 2, 3, 4, 6, 8, 12], day: [1, 2, 3, 7, 14] };
	for (const [count, unit] of [[1, 'day'], [2, 'day'], [7, 'day'], [24, 'hour'], [30, 'day']] as const)
		for (let width = 20; width <= 1600; width += 5)
			for (const label of [30, 45, 60]) {
				const w = Math.min(label, width);
				const pitch = (width + 3) / count;
				const place = (i: number) => Math.min(width - w, Math.max(0, i * pitch + (pitch - 3) / 2 - w / 2));
				const apart = (a: number, b: number) => place(b) - place(a) >= w + 8;
				const last = count - 1;
				const row = (step: number) => Array.from({ length: count }, (_, i) => i).filter((i) => i > 0 && (last - i) % step === 0);
				const step = steps[unit].find((s) => apart(last - s, last));
				const rest = (step ? row(step) : [last]).filter((i) => i === last || apart(0, i));
				const want = count === 1 || !apart(0, last) ? [last] : [0, ...rest];
				const got = axisTicks(count, width, label, unit);
				cases++;
				const fits = got.every((t, i) => Math.abs(t.left - place(t.index)) < 1e-6 && (i === 0 || apart(got[i - 1].index, t.index)));
				if (!fits || got.map((t) => t.index).join() !== want.join()) same([count, width, label], got, want);
			}
	for (const [count, width, label] of [[0, 9, 9], [7, 0, 9], [7, 9, 0]]) same([count, width, label], axisTicks(count, width, label, 'day'), []);
	settle();
});

// Models by output, the longest bar being the first one's; the week's grid holds each cell at its day
// and hour and nothing outside; there is usage as soon as one of the three lists has any.
it('ranks models and fills the week', () => {
	const outs = [0, 5, 10];
	for (const a of outs)
		for (const b of outs)
			for (const c of outs) {
				const list = [a, b, c].map((output, i) => ({ model: `m${i}`, input: 1, output, cache_read: 2, messages: 1 }) as ModelUsage);
				const top = Math.max(a, b, c);
				const want = [10, 5, 0].flatMap((out) => list.filter((r) => r.output === out));
				same([a, b, c], rankModels(list), want.map((r) => ({ ...r, total: r.output + 3, share: top ? r.output / top : 0 })));
			}
	for (const dow of [-1, 0, 6, 7])
		for (const hour of [-1, 0, 23, 24]) {
			const { grid, maxMessages } = buildHeatGrid([{ dow, hour, messages: 3, output: 4 }, { dow: 3, hour: 3, messages: 2, output: 1 }] as HeatmapCell[]);
			const inside = dow % 7 === dow && hour % 24 === hour && dow >= 0 && hour >= 0;
			same([dow, hour], [grid.length, new Set(grid.map((r) => r.length)).size, grid[0].length, maxMessages], [7, 1, 24, inside ? 3 : 2]);
			same([dow, hour], [grid.flat().reduce((n, c) => n + c.messages, 0), inside ? grid[dow][hour] : null], inside ? [5, { messages: 3, output: 4 }] : [2, null]);
		}
	for (let set = 0; set < 8; set++) {
		const some = (bit: number) => (set & bit ? [{}] : []) as never[];
		same(set, hasUsage({ buckets: some(1), models: some(2), heatmap: some(4) }), set > 0);
	}
	same('nothing loaded', hasUsage(undefined), false);
	settle();
});

it('labels bars in the reader’s language', () => {
	const at = new Date(2026, 10, 26, 14).getTime();
	same('axis', [axisLabel(at, 'day', 'en-US'), axisLabel(at, 'day', 'fr-FR'), axisLabel(at, 'hour', 'en-GB')], ['11/26', '26/11', '14:00']);
	same('bar', [bucketLabel(at, 'day', 'en-US'), bucketLabel(at, 'hour', 'ja-JP')], ['11/26/2026', '2026/11/26 14:00']);
	settle();
});
