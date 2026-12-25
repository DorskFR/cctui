import { afterAll, expect, it } from 'vitest';
import { markdownToSearchText } from './searchText';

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

const PIECES = [
	['word ', 'word '],
	['é日本🦀 ', 'é日本🦀 '],
	['`co de` ', 'co de '],
	['**bold** ', 'bold '],
	['*it* ', 'it '],
	['[link](https://x.y/z?a=1) ', 'link '],
	['\x1b[31mred\x1b[0m ', 'red '],
	['x < y & z ', 'x < y & z '],
	['![a](cctui-img://ab-1) ', ' '],
	['![a](cctui-img://s_1/ab-1) ', ' '],
	['\n## Head\n', ' Head '],
	['\n> quoted\n', ' quoted '],
	['\n- item\n', ' item '],
	['```sh\nls -l\n``` ', ' ls -l '],
	['```npm test``` ', ' npm test '],
	['```\n![a](cctui-img://ab-1)\n``` ', ' ![a](cctui-img://ab-1) '],
	['\n| h | **i** |\n|---|:-:|\n| c \\| d | `e` |\n', ' h i c | d e '],
	['\n| h | ```v w``` |\n|---|---|\n| ![a](cctui-img://ab-1) | x |\n', ' h v w x ']
] as const;

// A message shows every word that was written and no markup. The same pieces go through the server's
// twin in `cctui-server-kernel/src/search_text/every_case.rs`. Bound: up to 3 of 18 pieces.
it('shows every word of a message', () => {
	const texts: [string, string][] = [['', '']];
	for (let length = 0, from = 0; length < 3; length++) {
		const to = texts.length;
		for (const [written, shown] of texts.slice(from, to))
			for (const [w, s] of PIECES) texts.push([written + w, shown + s]);
		from = to;
	}
	for (const [written, shown] of texts)
		same(written, markdownToSearchText(written), shown.trim().replace(/\s+/g, ' '));
	settle();
});
