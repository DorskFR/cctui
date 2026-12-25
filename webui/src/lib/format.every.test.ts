import { afterAll, expect, it } from 'vitest';
import { compact, fishPath, hashHue, machineInitial, machineTint, modelAbbrev, modelFamily, modelShort, statusBadgeTone, usd } from './format';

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

/** Every sequence of up to `upto` blocks. */
function sequences<T>(blocks: readonly T[], upto: number): T[][] {
	const out: T[][] = [[]];
	for (let from = 0, n = 0; n < upto; n++) {
		const end = out.length;
		for (; from < end; from++) for (const b of blocks) out.push([...out[from], b]);
	}
	return out;
}

const SIZES: Record<string, number> = { '': 1, k: 1e3, M: 1e6, B: 1e9 };

// A short count is within half of its last digit of the real one, never shows 1000 in a unit, has a
// decimal except from 10k to 999k, and never falls when the count grows. Every count to 2500 and 150 around each step up to 999.9 billion.
it('shortens a count', () => {
	const near = [9_950, 10_000, 99_500, 100_000, 999_500, 1e6, 9.95e6, 1e7, 99.95e6, 999.95e6, 1e9, 1e10, 1e11, 999.9e9];
	const counts = [...Array(2501).keys(), ...near.flatMap((n) => Array.from({ length: 301 }, (_, i) => n - 150 + i))].sort((a, b) => a - b);
	let before = 0;
	for (const n of counts) {
		const text = compact(n);
		const [, digits = '', part = '', unit = ''] = /^(\d+)(\.\d)?([kMB]?)$/.exec(text) ?? [];
		const size = SIZES[unit] ?? 0;
		const value = Number(digits + part) * size;
		const half = unit ? (size * (part ? 0.1 : 1)) / 2 : 0;
		same([n, text], [Math.abs(value - n) <= half * (1 + 1e-9), Number(digits) < 1000, value >= before, unit !== '', part !== ''], [true, true, true, n >= 1000, n >= 1000 && (unit !== 'k' || n < 10_000)]);
		before = value;
	}
	settle();
});

// Money shows cents under 100 dollars, whole dollars above and four digits under a cent; none, less than
// none and no number are $0.00. Every amount in cents to 100 dollars.
it('writes money', () => {
	for (let c = 1; c < 10_000; c++) same(c, usd(c / 100), `$${Math.floor(c / 100)}.${String(c % 100).padStart(2, '0')}`);
	for (let n = 1; n < 100; n++) same(n, usd(n / 10_000), `$0.${String(n).padStart(4, '0')}`);
	for (let n = 100; n < 2000; n++) same(n, [usd(n), usd(n + 0.4), usd(n - 0.4 + 1)], [`$${n}`, `$${n}`, `$${n + 1}`]);
	for (const none of [0, -0, -5, Number.NaN, Infinity, -Infinity]) same(String(none), usd(none), '$0.00');
	settle();
});

/** A model's own name with its family and its shortest form. */
const MODELS = [
	['opus-4-8', 'opus', 'Op.'], ['3-5-sonnet-20241022', 'sonnet', 'Son.'], ['haiku-4-5', 'haiku', 'Ha.'], ['fable-5-1', 'fable', 'Fa.'], ['gpt-5-codex', 'gpt', 'GPT'],
	['gpt-5.6-sol', 'gpt', 'Sol.'], ['gpt-5.6-terra', 'gpt', 'Te.'], ['gpt-5.6-luna', 'gpt', 'Lu.'], ['gpt-6-astra', 'gpt', 'As.'], ['gpt-5-solaris', 'gpt', 'GPT'],
	['gemini-3-pro', 'gemini', 'Ge.'], ['grok-5', 'grok', 'Gr.'], ['o3-mini', 'o3', 'O3.'], ['o1', 'o1', 'O1.'], ['o4-mini', 'o4', 'O4.'], ['kimi-k3', 'kimi', 'Ki.'], ['glm-5', 'glm', 'Gl.'],
	['veo3-fast', 'veo3', 'Ve.'], ['nemo12-chat', 'nemo12', 'Ne.']
];

// A model is named by the last part of its id alone: whose account or which provider it came through
// changes nothing. Every model under every path, with and without the vendor's name.
it('names a model', () => {
	for (const path of ['', 'openai/', 'fireworks-ai/accounts/fireworks/models/', 'accounts/demo1-7o3k/models/', 'accounts/opus-team/models/', 'gpt-users/', 'sol/', '//']) for (const vendor of ['', 'claude-', 'Anthropic-']) for (const [name, family, abbrev] of MODELS) {
		for (const id of [path + vendor + name, `${path + vendor + name}/`]) same(id, [modelShort(id), modelFamily(id), modelAbbrev(id)], [name, family, abbrev]);
	}
	const shown = new Map(['claude-opus-4', 'claude-sonnet-5', 'claude-haiku-4', 'claude-fable-5', 'gpt-5', 'gpt-6-sol', 'gpt-6-terra', 'gpt-6-luna', 'gpt-6-astra', 'gemini-3', 'grok-5'].map((id) => [modelAbbrev(id), id]));
	same('abbreviations', shown.size, 11);
	for (const [status, tone] of [['active', 'ok'], ['new', 'info'], ['archived', 'danger'], ['ended', 'neutral'], ['', 'neutral'], ['Active', 'neutral']]) same(status, statusBadgeTone(status), tone);
	settle();
});

// A machine shrinks to its first letter, of any script, and the number at its end without the zeros before
// it. Every first part with every middle and every number. The tint is one hue of the wheel, the user's own first.
it('names a machine', () => {
	for (const [head, letter] of [['host', 'H'], ['  -lab', 'L'], ['Zed', 'Z'], ['3d', '3'], ['été', 'É'], ['東京', '東'], ['ферма', 'Ф']]) for (const middle of ['', '-', '-12-x', ' b.']) for (const [number, shown] of [['', ''], ['1', '1'], ['01', '1'], ['007 ', '7'], ['120', '120'], ['0', '0']]) {
		const label = head + middle + number;
		same(label, machineInitial(label), letter + shown);
		const hue = hashHue(label);
		same(label, [Number.isInteger(hue), hue >= 0, hue < 360, hashHue(label) === hue], [true, true, true, true]);
		for (const own of [0, 210, 359]) same([label, own], machineTint(label, own).startsWith(`--mh:${own};`), true);
		for (const none of [null, undefined]) same([label, 'none'], machineTint(label, none).startsWith(`--mh:${hue};`), true);
	}
	for (const none of ['', ' ', '--', '😀']) same(none, machineInitial(none), '?');
	same('spread', new Set(Array.from({ length: 200 }, (_, i) => hashHue(`host-${i}`))).size > 60, true);
	settle();
});

// A path keeps its last part whole, the ones before shrink to one letter (two after a dot, patterns stay),
// and a home becomes ~. Every path of up to three of eight parts under six starts.
it('shortens a path', () => {
	const parts = [['Documents', 'D'], ['.config', '.c'], ['日本', '日'], ['😀dir', '😀'], ['*', '*'], ['{a,b}', '{a,b}'], ['..', '..'], ['home', 'h']];
	const starts = [['/home/me', '~', '~'], ['/Users/me.x', '~', '~'], ['/srv', '/srv', '/s'], ['/homes/me', '/h/me', '/h/m'], ['/x/home/me', '/x/h/me', '/x/h/m'], ['rel', 'rel', 'r']];
	for (const [start, alone, before] of starts) for (const path of sequences(parts, 3)) for (const end of ['', '/', '//']) {
		const full = [start, ...path.map(([name]) => name)].join('/') + end;
		const short = path.map(([name, letter], i) => (i === path.length - 1 ? name : letter));
		same(full, fishPath(full), path.length ? [before, ...short].join('/') : alone);
	}
	for (const [path, want] of [['', ''], ['/', '/'], ['//', '/'], ['/home', '/home'], ['/Users/', '/Users'], ['~/a/b', '~/a/b'], ['~/Documents/b', '~/D/b']]) same(path, fishPath(path), want);
	settle();
});
