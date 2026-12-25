import { afterAll, expect, it } from 'vitest';
import { formatStat } from './statText';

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

// A whole number, never below zero, with its unit in one or many, shortened from a thousand on unless
// asked not to; money keeps its cents. Every kind at both sides of every step.
it('writes a number with its unit', () => {
	const kinds = { tokens: ['token', 'tokens'], tools: ['tool', 'tools'], files: ['file', 'files'], messages: ['message', 'messages'], input: ['input', 'input'], output: ['output', 'output'], cache: ['cached', 'cached'] } as const;
	const values: [number, string, string][] = [
		[-3, '0', '0'], [NaN, '0', '0'], [Infinity, '0', '0'], [0, '0', '0'], [0.4, '0', '0'], [0.5, '1', '1'], [1, '1', '1'], [1.4, '1', '1'], [2, '2', '2'], [999, '999', '999'],
		[999.6, '1k', '1,000'], [1000, '1k', '1,000'], [1234, '1.2k', '1,234'], [25_000_000, '25M', '25,000,000']
	];
	for (const [value, short, long] of values) {
		for (const kind of Object.keys(kinds) as (keyof typeof kinds)[]) {
			const unit = kinds[kind][short === '1' ? 0 : 1];
			same([value, kind], [formatStat(value, kind), formatStat(value, kind, true), formatStat(value, kind, false)], [`${short} ${unit}`, `${short} ${unit}`, `${long} ${unit}`]);
		}
	}
	for (const [value, text] of [[-1, '$0.00'], [NaN, '$0.00'], [0, '$0.00'], [0.004, '$0.0040'], [2.375, '$2.38'], [250.4, '$250']] as const) same(value, formatStat(value, 'cost'), text);
	settle();
});
