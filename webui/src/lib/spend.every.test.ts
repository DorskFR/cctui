import { afterAll, expect, it } from 'vitest';
import { langfuseCostLabel } from './spend';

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

// Cents from a dollar on, a third digit below.
it('writes the traced cost', () => {
	const table: [number, string][] = [
		[0, '$0.000'], [0.0004, '$0.000'], [0.0126, '$0.013'], [0.999, '$0.999'], [1, '$1.00'], [1.236, '$1.24'], [120, '$120.00'],
		[NaN, '$0.000'], [Infinity, '$0.000']
	];
	for (const [cost, label] of table) same(cost, langfuseCostLabel(cost), label);
	settle();
});
