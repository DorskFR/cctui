import { afterAll, expect, it } from 'vitest';
import { AUTO_LISTS, classifiesAllShell, parseRules, readList, setClassifyAllShell, writeList } from './auto-mode.logic';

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

const BUILT_IN = '$defaults';
const lists = <T>(of: readonly T[], max: number): T[][] =>
	max === 0 ? [[]] : [[], ...of.flatMap((x) => lists(of, max - 1).map((rest) => [x, ...rest]))];
const orders = lists(['a', 'b', BUILT_IN], 3).filter((l) => new Set(l).size === l.length);

// A list that is not stored is the built-in rules alone; in a stored one they count where they stand,
// and what is no text is skipped. Writing changes one list: the built-in rules keep their place
// among the rules (first when they had none, last when fewer are left), a list of only them is not
// stored, and neither is an empty block. Every stored list over two rules and the marker, against
// every new list of up to three rules, beside other settings or not.
it('reads and writes a rule list', () => {
	for (const list of AUTO_LISTS)
		for (const before of [undefined, ...orders])
			for (const other of [{}, { autoMode: { classifyAllShell: true } }]) {
				const mode = { ...other.autoMode, ...(before ? { [list]: [7, ...before, null] } : {}) };
				const settings = { x: 1, ...(before || other.autoMode ? { autoMode: mode } : {}) };
				const input = JSON.stringify(settings);
				same(input, readList(settings, list), {
					rules: (before ?? []).filter((r) => r !== BUILT_IN),
					defaults: before === undefined || before.includes(BUILT_IN)
				});
				for (const rules of lists(['a', 'c'], 3))
					for (const defaults of [true, false]) {
						const got = writeList(settings, list, { rules, defaults });
						const place = Math.min(rules.length, Math.max(0, before?.indexOf(BUILT_IN) ?? 0));
						const stored = defaults ? rules.toSpliced(place, 0, BUILT_IN) : rules;
						const gone = defaults && rules.length === 0;
						const want = { ...other.autoMode, ...(gone ? {} : { [list]: stored }) };
						const { autoMode, ...rest } = got as { autoMode?: Record<string, unknown> };
						const sorted = (o: object | undefined) => o && Object.entries(o).sort();
						same([input, rules, defaults], rest, { x: 1 });
						same([input, rules, defaults], sorted(autoMode), Object.keys(want).length ? sorted(want) : undefined);
						same([input, rules, defaults], readList(got, list), { rules, defaults });
					}
				same('input untouched', JSON.stringify(settings), input);
			}
	settle();
});

// The shell switch is on only when stored as true, and switching it touches no list. A block that is
// no object counts as none.
it('switches the shell option', () => {
	for (const autoMode of [undefined, null, 'x', [true], {}, { classifyAllShell: true }, { classifyAllShell: 'yes' }, { classifyAllShell: false, allow: ['a'] }]) {
		const lit = JSON.stringify(autoMode) === '{"classifyAllShell":true}';
		same(autoMode, classifiesAllShell({ autoMode }), lit);
		const rest = autoMode && 'allow' in Object(autoMode) ? { allow: ['a'] } : {};
		same(autoMode, readList({ autoMode }, 'allow'), 'allow' in rest ? { rules: ['a'], defaults: false } : { rules: [], defaults: true });
		const on = setClassifyAllShell({ autoMode }, true);
		const off = setClassifyAllShell({ autoMode }, false);
		same(autoMode, [classifiesAllShell(on), classifiesAllShell(off)], [true, false]);
		same(autoMode, Object.entries(on.autoMode ?? {}).sort(), Object.entries({ ...rest, classifyAllShell: true }).sort());
		same(autoMode, off, 'allow' in rest ? { autoMode: rest } : {});
	}
	settle();
});

// One rule a line, trimmed, never the marker. Every text of up to five of four pieces.
it('reads rules typed one a line', () => {
	for (const parts of lists(['a', ' ', '\n', BUILT_IN], 5)) {
		const text = parts.join('');
		same(text, parseRules(text), (text.match(/[^\s](?:[^\n]*[^\s])?/g) ?? []).filter((r) => r !== BUILT_IN));
	}
	settle();
});
