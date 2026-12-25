import { afterAll, expect, it } from 'vitest';
import { applyMention, findTrigger, moveSelection } from './mention';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 10) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

// A list opens for a `#` that no letter, digit, `_` or `#` precedes, with no blank up to the caret,
// and the token takes the place of just that. A letter of a script without blanks between words is no
// hindrance. The terminal app has the same table in `cctui-tui/src/app/mentions/every_case.rs`, but
// refuses those too. Bound: 19 texts before, 10 after, 5 behind the caret.
it('replaces what was typed after the #', () => {
	const befores: [string, boolean][] = [
		['', true],
		['look at ', true],
		['line\n', true],
		['日本 ', true],
		['(', true],
		['🦀', true],
		['a-', true],
		['#x ', true],
		['a #s-b (Beta) ', true],
		['C', false],
		['7', false],
		['_', false],
		['#', false],
		['é', false],
		['日', true],
		['見て', true],
		['サーバー', true],
		['𝒳', false],
		['a.com/x', false]
	];
	const queries = ['', 'b', 'BETA', 's-b', 'S-É', '日', 'dev/beta', 'be ta', 'b\n', ' '];
	for (const [before, opens] of befores)
		for (const query of queries)
			for (const after of ['', ' tail', '日本', '\n#x', '#']) {
				const typed = `${before}#${query}`;
				const text = typed + after;
				const got = findTrigger(text, typed.length);
				const want = opens && !/\s/.test(query) ? { start: before.length, query } : null;
				same([text, typed.length], got, want);
				if (!got || !want) continue;
				for (const [name, token] of [['Bé', '#s-1 (Bé) '], [' ', '#s-1 '], [null, '#s-1 ']] as const)
					same([text, name], applyMention(text, typed.length, got, { id: 's-1', name }), {
						text: before + token + after,
						caret: (before + token).length
					});
			}
	for (let length = 0; length < 5; length++)
		for (let at = 0; at < Math.max(length, 1); at++) {
			same([at, length], moveSelection(at, 1, length), at + 1 < length ? at + 1 : 0);
			same([at, length], moveSelection(at, -1, length), at > 0 ? at - 1 : Math.max(length - 1, 0));
		}
	settle();
});
