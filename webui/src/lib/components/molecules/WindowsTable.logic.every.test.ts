import { expect, it } from 'vitest';
import type { TokenUsageWindows } from '@bindings/TokenUsageWindows';
import { buildWindowRows } from './WindowsTable.logic';

// One row a window, shortest first, with its share of the month, at most all of it, and zeros where
// nothing is known. Every size of the shown and the monthly window, each missing or not.
it('lists the usage windows', () => {
	const keys = ['hour', 'today', 'day', 'week', 'month'] as const;
	const window = (n: number | null) => (n === null ? undefined : { input: n, output: 2 * n, cache_read: 3 * n });
	const wrong: unknown[] = [];
	let cases = 0;
	for (const shown of [null, 0, 1, 5, 10, 20])
		for (const month of [null, 0, 10])
			for (const key of [...keys, null]) {
				const windows = key === null ? undefined : ({ month: window(month), [key]: window(shown) } as unknown as TokenUsageWindows);
				const size = (k: string) => (key === null ? 0 : ((k === key ? shown : k === 'month' ? month : null) ?? 0));
				const all = size('month');
				const want = keys.map((k) => {
					const n = size(k);
					return { key: k, input: n, output: 2 * n, cache_read: 3 * n, total: 6 * n, share: n === 0 ? 0 : n >= all ? 1 : n / all };
				});
				const got = buildWindowRows(windows);
				cases++;
				if (JSON.stringify(got) !== JSON.stringify(want)) wrong.push([windows, got, want]);
			}
	expect(wrong.slice(0, 3)).toEqual([]);
	console.info(`akashi: {"cases": ${cases}, "complete": true}`);
});
