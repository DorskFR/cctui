import { afterAll, expect, it } from 'vitest';
import {
	blankPack,
	formFromRules,
	incompletePacks,
	invalidIdentities,
	invalidLimits,
	parseLimit,
	parseList,
	rulesFromForm
} from './dispatchPolicy.logic';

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

const NONE = formFromRules(null);
const LISTS = ['dispatchers', 'profiles', 'adapters', 'models', 'identities'] as const;
const texts = (max: number): string[] => (max === 0 ? [''] : ['', ...['a', 'b', ',', ' ', '\n'].flatMap((c) => texts(max - 1).map((t) => c + t))]);

// Names are parted by commas, spaces or lines, each kept once in the order written, and come back
// after a save. Every text of up to five of five characters, in one of the five lists.
it('reads the name lists', () => {
	texts(5).forEach((text, i) => {
		const field = LISTS[i % 5];
		const want = [...new Set(text.match(/[^\s,]+/g) ?? [])];
		const rules = rulesFromForm({ ...NONE, [field]: text });
		same(text, parseList(text), want);
		same(text, LISTS.map((f) => rules[f]), LISTS.map((f) => (f === field ? want : [])));
		same(text, formFromRules(rules), { ...NONE, [field]: want.join(', ') });
	});
	settle();
});

/** A limit as typed, the number it means, and whether it is refused instead of saved as no limit. */
const LIMITS: [string, number | undefined, boolean][] = [
	['', undefined, false], [' \n', undefined, false], ['0', undefined, true], ['-1', undefined, true], ['1.5', undefined, true],
	['10m', undefined, true], ['x', undefined, true], ['1', 1, false], [' 30 ', 30, false]
];

// A limit is a positive whole number, blank is none, anything else is flagged by its field. Every
// triple of nine values for the three limits.
it('reads the three limits', () => {
	for (const [maxTimeout, t, badT] of LIMITS) {
		same(maxTimeout, parseLimit(maxTimeout), t);
		for (const [maxConcurrent, c, badC] of LIMITS)
			for (const [dailyCap, d, badD] of LIMITS) {
				const form = { ...NONE, maxTimeout, maxConcurrent, dailyCap };
				const input = [maxTimeout, maxConcurrent, dailyCap];
				const rules = rulesFromForm(form);
				same(input, [rules.max_timeout_minutes, rules.max_concurrent, rules.daily_cap], [t, c, d]);
				const flags = { maxTimeout: badT, maxConcurrent: badC, dailyCap: badD };
				same(input, invalidLimits(form), Object.entries(flags).flatMap(([field, bad]) => (bad ? [field] : [])));
				const again = formFromRules(rules);
				same(input, [again.maxTimeout, again.maxConcurrent, again.dailyCap], [t, c, d].map((n) => (n ? `${n}` : '')));
			}
	}
	settle();
});

// A pack without name and url is a leftover, one with only one of them is refused; ref and subdir
// are optional. Every pack over three spellings per field, alone and after a whole one.
it('reads the context packs', () => {
	const words: [string, string | undefined][] = [['', undefined], [' ', undefined], [' x ', 'x']];
	const whole = { name: 'n', url: 'u' };
	for (const [name, n] of words)
		for (const [url, u] of words)
			for (const [ref, r] of words)
				for (const [subdir, s] of words)
					for (const before of [[], [{ ...blankPack(), ...whole }]]) {
						const form = { ...NONE, packs: [...before, { name, url, ref, subdir }] };
						const kept = n || u ? [{ name: n ?? '', url: u ?? '', ref: r, subdir: s }] : [];
						const want = [...before.map(() => whole), ...kept];
						const rules = rulesFromForm(form);
						same(form.packs, rules.context_packs, want);
						same(form.packs, incompletePacks(form), (n === undefined) !== (u === undefined));
						same(form.packs, formFromRules(rules).packs, want.map((p) => ({ ...blankPack(), ...JSON.parse(JSON.stringify(p)) })));
					}
	settle();
});

// An identity is 1 to 32 lowercase letters, digits or dashes. Every ASCII sign inside a name, the
// lengths around 32, and mixed lists.
it('flags identities the server refuses', () => {
	for (let code = 33; code < 127; code++) {
		const sign = String.fromCharCode(code);
		if (sign === ',') continue;
		const ok = 'abcdefghijklmnopqrstuvwxyz0123456789-'.includes(sign);
		for (const name of [sign, `${sign}a`, `a${sign}`])
			same(name, invalidIdentities({ ...NONE, identities: `ok, ${name} fine` }), ok ? [] : [name]);
	}
	for (const n of [1, 31, 32, 33]) {
		const name = 'x'.repeat(n);
		same(n, invalidIdentities({ ...NONE, identities: name }), n > 32 ? [name] : []);
	}
	same('none', invalidIdentities(NONE), []);
	settle();
});
