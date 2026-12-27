import { afterAll, expect, it } from 'vitest';
import type { SoftLimitConfig } from '#lib/queries/index.ts';
import {
	capFromBar,
	capToBar,
	isDenseWidth,
	paceOk,
	readoutColumns,
	resetIn,
	resetInShort,
	usdPct,
	usdReadout,
	withCap,
	type ReadoutMeasure
} from './cap-bar.logic';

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

// The bar at its end means no cap. Every tenth of a percent from -1 to 101.
it('reads a cap off the bar and puts it back', () => {
	for (let tenths = -10; tenths <= 1010; tenths++) {
		const stored = tenths >= 1000 ? null : Math.max(0, Math.floor((tenths + 5) / 10));
		same(tenths, capFromBar(tenths / 10), stored);
		same(tenths, capToBar(tenths / 10), tenths < 0 || tenths > 1000 ? 100 : tenths / 10);
	}
	for (const none of [null, undefined]) same(none, capToBar(none), 100);
	same(null, capFromBar(null), null);
	settle();
});

// Spend is a share of a positive cap, held within 0 to 100; without one it is only an amount.
it('reads dollars against their cap', () => {
	const table: [number | null, number | null | undefined, number | null, string | null][] = [
		[null, null, null, null], [null, 5, null, null], [0, null, null, '$0.00'], [1.2, undefined, null, '$1.20'],
		[1.2, 0, null, '$1.20 / $0.00'], [1.2, -1, null, '$1.20 / $-1.00'], [0, 5, 0, '$0.00 / $5.00'],
		[-1, 5, 0, '$-1.00 / $5.00'], [1.2, 5, 24, '$1.20 / $5.00'], [0.99, 200, 0, '$0.99 / $200.00'],
		[1, 200, 1, '$1.00 / $200.00'], [4.99, 5, 100, '$4.99 / $5.00'], [5, 5, 100, '$5.00 / $5.00'],
		[9, 5, 100, '$9.00 / $5.00'], [0.5, 1, 50, '$0.50 / $1.00']
	];
	for (const [amount, cap, pct, readout] of table) {
		same([amount, cap], usdPct(amount, cap), pct);
		same([amount, cap], usdReadout(amount, cap), readout);
	}
	settle();
});

// The server takes a pace of 1 to 100, and none. Both sides of each end.
it('knows a pace the server refuses', () => {
	const table: [number | null | undefined, boolean][] = [
		[null, true], [undefined, true], [-1, false], [0, false], [0.99, false], [1, true], [1.5, true],
		[100, true], [100.1, false], [NaN, false], [Infinity, false]
	];
	for (const [pace, ok] of table) same(`${pace}`, paceOk(pace), ok);
	settle();
});

// Time to a reset, to the nearest minute, and cut to its largest unit in the short form, which never
// says zero. Half a minute around every minute of three days; past, absent and unreadable say nothing.
it('counts down to a reset', () => {
	const now = Date.parse('2026-12-02T00:00:00Z');
	const units = (minutes: number) => [Math.floor(minutes / 1440), Math.floor(minutes / 60) % 24, minutes % 60];
	for (let minutes = 0; minutes < 4320; minutes++)
		for (const ms of [minutes * 60_000 - 30_000, minutes * 60_000 + 29_999]) {
			const iso = new Date(now + ms).toISOString();
			const [d, h, min] = units(minutes);
			const long = d ? `${d}d ${h}h` : h ? `${h}h${min < 10 ? '0' : ''}${min}` : `${min} min`;
			const short = d ? `${d}d` : h ? `${h}h` : `${min || 1}m`;
			cases += 2;
			if (resetIn(iso, now) !== (ms > 0 ? long : null)) same(ms, resetIn(iso, now), long);
			if (resetInShort(iso, now) !== (ms > 0 ? short : null)) same(ms, resetInShort(iso, now), short);
		}
	for (const none of [null, undefined, '', 'soon', new Date(now).toISOString()]) {
		same(none, resetIn(none, now), null);
		same(none, resetInShort(none, now), null);
	}
	settle();
});

// A row stacks when its measured width is less than readout plus 8.5 rem; the readout counts 8.75 rem
// until it is measured. Both sides of the limit.
it('stacks a row that is too narrow', () => {
	for (const rem of [16, 20])
		for (const readout of [0, 1, 90, 400]) {
			const need = (readout || 8.75 * rem) + 8.5 * rem;
			for (const width of [0, 1, need - 1, need, need + 1])
				same([width, readout, rem], isDenseWidth(width, readout, rem), width !== 0 && width < need);
		}
	same('defaults', [isDenseWidth(275), isDenseWidth(276)], [true, false]);
	settle();
});

// Rows of one group that end within a pixel of each other share the widest readout, rounded up.
// All lists of up to four rows in two groups at 300, 301 or 600 with two widths; between 300 and 301
// there is no third edge, so who shares with whom does not depend on the order.
it('lines up the readouts of one column', () => {
	const rows: ReadoutMeasure[] = ['a', 'b'].flatMap((group) =>
		[300, 301, 600].flatMap((right) => [70.2, 95].map((width) => ({ group, right, width })))
	);
	const walk = (list: ReadoutMeasure[]) => {
		const want = list.map((r) =>
			Math.max(...list.filter((o) => o.group === r.group && o.right < 500 === r.right < 500).map((o) => (o.width < 71 ? 71 : 95)))
		);
		same(list, readoutColumns(list), want);
		if (list.length < 3) for (const r of rows) walk([...list, r]);
	};
	walk([]);
	same('apart', readoutColumns([{ group: 1, right: 0, width: 1 }, { group: 1, right: 1.1, width: 2 }]), [1, 2]);
	settle();
});

// Setting a cap changes that one number of that one window; a window with nothing left goes. Every
// content of the window, beside another one.
it('writes a moved cap into the limits', () => {
	const other = { weekly_all: { cap_pct: 1 } };
	for (const cap of [null, 0, 75])
		for (const cap_usd of [undefined, null, 0])
			for (const bypass_minutes of [undefined, null, 0])
				for (const pace_cap of [undefined, 1.5])
					for (const before of [undefined, 50]) {
						const rest = JSON.parse(JSON.stringify({ cap_usd, bypass_minutes, pace_cap })) as SoftLimitConfig;
						const kept = Object.values(rest).some((v) => v !== null);
						const limits = { session: { cap_pct: before, ...rest }, ...other };
						const input = JSON.stringify(limits);
						const got = withCap(limits, 'session', cap);
						const { session, ...others } = got;
						same([input, cap], others, other);
						same([input, cap], session && { ...session, cap_pct: undefined }, kept || cap !== null ? rest : undefined);
						if (session) same([input, cap], session.cap_pct, cap);
						same('input untouched', limits, JSON.parse(input));
					}
	for (const none of [null, undefined, {}]) {
		same(none, withCap(none, 'session', 40), { session: { cap_pct: 40 } });
		same(none, withCap(none, 'session', null), {});
	}
	settle();
});
