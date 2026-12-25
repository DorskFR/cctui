// @vitest-environment happy-dom
import { describe, it, expect } from 'vitest';
import type { UsageHistorySample } from '#lib/queries/index.ts';
import { lookbackMs, polyline, windowLines, windowMs } from './window-history';

const sample = (sampledAt: string, resetsAt: string, utilization: number): UsageHistorySample => ({
	window_key: 'session',
	utilization,
	amount_usd: null,
	resets_at: resetsAt,
	sampled_at: sampledAt,
	source: 'poll'
});

describe('windowLines', () => {
	it('groups samples by window instance and places them on the elapsed fraction', () => {
		const lines = windowLines(
			[
				sample('2026-09-11T14:00:00Z', '2026-09-11T17:00:00.300Z', 30),
				sample('2026-09-11T09:30:00Z', '2026-09-11T12:00:00Z', 50),
				sample('2026-09-11T12:30:00Z', '2026-09-11T17:00:00Z', 10),
				{ ...sample('2026-09-11T12:30:00Z', '2026-09-11T17:00:00Z', 99), window_key: 'weekly_all' }
			],
			'session'
		);
		expect(lines.map((l) => l.resetsAt)).toEqual(['2026-09-11T12:00:00Z', '2026-09-11T17:00:00Z']);
		expect(lines[0].points).toEqual([{ x: 0.5, y: 50 }]);
		expect(lines[1].points.map((p) => p.y)).toEqual([10, 30]);
		expect(lines[1].points[0].x).toBeCloseTo(0.1);
	});

	it('spreads a window of 30 days over its whole length', () => {
		const len = windowMs('weekly_all', 30 * 86_400);
		const day = (at: string) => ({ ...sample(at, '2026-10-31T00:00:00Z', 40), window_key: 'weekly_all' });
		const [line] = windowLines([day('2026-10-04T00:00:00Z'), day('2026-10-16T00:00:00Z')], 'weekly_all', len);
		expect(line.points.map((p) => p.x)).toEqual([expect.closeTo(0.1), expect.closeTo(0.5)]);
		expect(lookbackMs('weekly_all', len)).toBe(90 * 86_400_000);
		expect(lookbackMs('weekly_all', windowMs('weekly_all'))).toBe(35 * 86_400_000);
	});

	it('ignores unknown windows and samples without a reset', () => {
		expect(windowLines([sample('2026-09-11T14:00:00Z', '2026-09-11T17:00:00Z', 1)], 'nope')).toEqual([]);
		expect(windowLines([{ ...sample('2026-09-11T14:00:00Z', '', 1), resets_at: null }], 'session')).toEqual([]);
	});
});

describe('polyline', () => {
	it('maps to a 100x100 viewBox and caps overage', () => {
		expect(polyline({ resetsAt: '', points: [{ x: 0.5, y: 25 }, { x: 1, y: 120 }] })).toBe('50.00,75.00 100.00,0.00');
	});
});
