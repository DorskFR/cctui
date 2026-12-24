import { afterAll, expect, it } from 'vitest';
import { PAGE_IDS, diffCount, groupPage, isPageId, looseSettings, pagesFor, settingsSlice, softFlat } from './pages.logic';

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

// Which pages each provider kind has: its harness's settings pages by family, limit resets only for
// the first-party two. An unknown kind counts as an Anthropic one. Every kind and page.
it('lists the pages of a provider', () => {
	const pages: Record<string, string> = {
		anthropic: 'aliases limits resets ui privacy tools auto models gateway advanced',
		openai: 'aliases limits resets speed reasoning privacy models gateway advanced',
		'anthropic-compatible': 'aliases limits ui privacy tools auto models gateway advanced',
		'openai-compatible': 'aliases limits speed reasoning privacy models gateway advanced',
		fireworks: 'aliases limits models gateway advanced',
		google: 'aliases limits models gateway advanced',
		unknown: 'aliases limits ui privacy tools auto models gateway advanced'
	};
	for (const [kind, want] of Object.entries(pages)) {
		same(kind, pagesFor(kind), want.split(' '));
		for (const id of want.split(' ')) same(id, isPageId(id), true);
	}
	for (const id of PAGE_IDS) same(id, Object.values(pages).some((p) => p.split(' ').includes(id)), true);
	for (const id of ['', 'credential', '__proto__', 'Limits']) same(id, isPageId(id), false);
	const groups: Record<string, string[]> = {
		ui: ['UI & transcript', 'Notifications', 'thinking'],
		privacy: ['Privacy & memory', 'Privacy', 'telemetry'],
		speed: ['Speed & cost'],
		reasoning: ['Reasoning'],
		tools: ['Skills & workflows', 'Editing & safety', 'Remote control', 'skills'],
		gateway: ['tokens', 'timeouts', 'context', 'cache', 'model', 'sessions'],
		advanced: ['something new', '', 'Thinking']
	};
	for (const [page, titles] of Object.entries(groups)) for (const title of titles) same(title, groupPage(title), page);
	settle();
});

// The number of keys whose value differs, a missing one and an empty one being the same. Every pair
// of objects with two keys over eight values each.
it('counts the changes', () => {
	const values = [undefined, null, 0, '', false, 'a', ['a'], { a: 1 }];
	const kind = (i: number) => Math.max(1, i);
	const every = values.flatMap((a, i) => values.map((b, j) => [a, i, b, j] as const));
	for (const [a, i, b, j] of every) for (const [c, k, d, l] of every) {
		const [left, right] = [{ x: a, ...(b === undefined ? {} : { y: b }) }, { x: structuredClone(c), y: structuredClone(d) }];
		same([left, right], diffCount(left, right), (kind(i) === kind(k) ? 0 : 1) + (kind(j) === kind(l) ? 0 : 1));
	}
	settle();
});

// Every limit of a window is one entry, an empty one none. Every filled set of four limits.
it('lays out the limits one by one', () => {
	const fields = ['cap', 'capUsd', 'bypass', 'paceCap'] as const;
	for (let set = 0; set < 16; set++) {
		const [cap, capUsd, bypass, paceCap] = fields.map((_, i) => (set & (1 << i) ? i : null));
		const want = fields.flatMap((f, i) => (set & (1 << i) ? [[`s.${f}`, i]] : []));
		const none = { cap: null, capUsd: null, bypass: null, paceCap: null };
		same(set, softFlat({ s: { cap, capUsd, bypass, paceCap }, w: none }), Object.fromEntries(want));
	}
	settle();
});

// A page shows the settings and env names it asks for, when set, `false` and null included; what no
// page claims is left over, env aside. Every value of a key with every kind of env.
it('cuts the settings by page', () => {
	const values = [undefined, null, false, '', 'v'];
	for (const a of values)
		for (const x of values)
			for (const env of [undefined, null, 'x', 7, ['v'], { X: x, Y: 'y' }]) {
				const settings = { a, b: 1, env };
				const own = env !== null && typeof env === 'object' && 'X' in env && x !== undefined;
				const want = { ...(a === undefined ? {} : { a }), ...(own ? { 'env.X': x } : {}) };
				const got = settingsSlice(settings, ['a', 'c'], ['X', 'Z', '0']);
				same(settings, [Object.keys(got), got], [Object.keys(want), want]);
				same(settings, looseSettings(settings, new Set(['a'])), [['b', 1]]);
				same(settings, looseSettings(settings, new Set()), [['a', a], ['b', 1]]);
			}
	settle();
});
