import { afterAll, expect, it } from 'vitest';
import type { EnvVar } from '@bindings/EnvVar';
import type { SettingKey } from '@bindings/SettingKey';
import type { SettingsCatalogResponse } from '@bindings/SettingsCatalogResponse';
import { applyPreset, getKnob, knobEnvNames, knobGroups, knobKeyNames, overriddenCount, setKnob } from './knobs.logic';

type Blob = Record<string, unknown>;
let cases = 0;
let wrong: string[] = [];
const text = (v: unknown) =>
	JSON.stringify(v, (_, x) =>
		x && typeof x === 'object' && !Array.isArray(x) ? Object.fromEntries(Object.entries(x).sort()) : x
	);
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	if (JSON.stringify(got) !== JSON.stringify(want) && text(got) !== text(want) && wrong.length < 5) wrong.push(`${text(input)}: ${text(got)}, not ${text(want)}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

const key = (over: Partial<SettingKey>): SettingKey => ({
	name: 'k', tag: 'safe', source: 'schema', type: 'boolean', enum: null, default: null, notes: null, group: null, label: null, ...over
});
const env = (over: Partial<EnvVar>): EnvVar => ({
	name: 'E', group: 'tokens', tag: 'safe', kind: 'string', values: null, settings_equiv: null, env_alias_of: null, label: null, notes: null, ...over
});
const catalog = (keys: SettingKey[], vars: EnvVar[]): SettingsCatalogResponse => ({
	keys, env: vars, preset: { id: 'q', name: 'Q', description: '', settings: {}, env: {} }, blocked: []
});
const rows = (keys: SettingKey[], vars: EnvVar[] = []) => knobGroups(catalog(keys, vars)).flatMap((g) => g.knobs);

// What a row looks like. A key is a number field, a text field, a picker when it lists its values, or
// else on/off/unset, never on/off for a number or a text. Every type with and without values, a twin
// and texts; every kind of variable that stands alone or for a key that has no row.
it('draws one row', () => {
	const controls: Record<string, [string, string]> = {
		string: ['string', 'enum'], number: ['number', 'number'], boolean: ['tristate', 'tristate'], bool: ['tristate', 'tristate']
	};
	for (const [type, control] of [...Object.entries(controls), [null, ['tristate', 'tristate']] as const])
		for (const list of [null, 'a, b,c'])
			for (const twin of [false, true])
				for (const said of [false, true]) {
					const words = said ? { label: 'L', notes: 'N', tag: 'care' as const } : {};
					const got = rows([key({ type, enum: list, group: 'G', ...words })], twin ? [env({ settings_equiv: 'k' })] : []);
					same([type, list, twin, said], got, [{
						id: 's:k', label: said ? 'L' : 'k', sub: twin ? 'k · E' : 'k', care: said, control: control[list ? 1 : 0],
						loc: 'setting', name: 'k', values: list ? ['a', 'b', 'c'] : undefined, envName: twin ? 'E' : undefined, note: said ? 'N' : ''
					}]);
				}
	const kinds = { flag: 'toggle', number: 'number', enum: 'enum', string: 'string' } as const;
	for (const [kind, control] of Object.entries(kinds))
		for (const stands of [null, 'k', 'listed', 'nowhere'])
			for (const said of [false, true]) {
				const words = said ? { label: 'L', notes: 'N', tag: 'care' as const, values: ['a'] } : {};
				const got = rows([key({}), key({ name: 'listed', enum: 'a, b' })], [env({ kind: kind as EnvVar['kind'], settings_equiv: stands, ...words })]);
				same([kind, stands, said], got, [{
					id: 'e:E', label: said ? 'L' : 'E', sub: stands ? `E · ${stands}` : 'E', care: said, control,
					loc: stands ? 'setting' : 'env', name: stands ?? 'E', values: said ? ['a'] : undefined, note: said ? 'N' : '',
					envName: stands ? 'E' : undefined, settingsValues: stands === 'listed' ? ['a', 'b'] : undefined
				}]);
			}
	settle();
});

// Everything curated has exactly one row: keys first, then variables, groups in order of appearance.
// No row for a key without a group, a second name of a variable, or a variable whose key has a row.
// Every list of three keys in three groups with every list of three variables of six sorts.
it('gives everything one row', () => {
	const groups = [null, 'Reasoning', 'Privacy'];
	const sorts = [
		{ group: 'tokens' }, { group: 'cache' }, { group: 'tokens', env_alias_of: 'x' },
		{ group: 'cache', settings_equiv: 'k0' }, { group: 'tokens', settings_equiv: 'k2' }, { group: 'cache', settings_equiv: 'gone' }
	];
	const page: Record<string, string> = { Reasoning: 'reasoning', Privacy: 'privacy', tokens: 'gateway', cache: 'gateway' };
	for (let i = 0; i < 27; i++) {
		const keys = [i % 3, Math.floor(i / 3) % 3, Math.floor(i / 9)].map((g, n) => key({ name: `k${n}`, group: groups[g] }));
		const shown = keys.filter((k) => k.group !== null);
		for (let j = 0; j < 216; j++) {
			const vars = [j % 6, Math.floor(j / 6) % 6, Math.floor(j / 36)].map((s, n) => env({ name: `E${n}`, ...sorts[s] }));
			const alone = vars.filter((e) => !e.env_alias_of && !shown.some((k) => k.name === e.settings_equiv));
			const ids = [...shown.map((k) => [k.group as string, `s:${k.name}`]), ...alone.map((e) => [e.group, `e:${e.name}`])];
			const titles = [...new Set(ids.map(([title]) => title))];
			const got = knobGroups(catalog(keys, vars)).map((g) => [g.title, g.page, g.knobs.map((k) => k.id)]);
			same([i, j], got, titles.map((title) => [title, page[title], ids.filter(([t]) => t === title).map(([, id]) => id)]));
		}
	}
	same('no catalog', knobGroups(undefined), []);
	settle();
});

const [onOff, count, name, model, effort] = [
	[key({ group: 'G' })], [key({ type: 'number', group: 'G' })], [key({ type: 'string', group: 'G' })],
	[key({ type: 'string' })], [key({ type: 'string', enum: 'low, high' })]
];
const twin = (over: Partial<EnvVar> = {}) => [env({ settings_equiv: 'k', ...over })];
// A whole number: Codex is not told any other.
const whole = (v: string): [unknown?] => {
	const kept: Record<string, number> = { "7": 7, "0": 0, "-1.5": -1 };
	return v in kept ? [kept[v]] : [];
};
// Per sort of row: where a typed value ends up, as [key, variable]; nothing for one it cannot hold.
const sorts: [ReturnType<typeof rows>[0], (v: string) => [unknown?, string?]][] = [
	[rows(onOff)[0], (v) => (v === 'true' || v === 'false' ? [v === 'true'] : [])],
	[rows(onOff, twin())[0], (v) => (v === 'true' || v === 'false' ? [v === 'true'] : [])],
	[rows(count)[0], whole],
	[rows(count, twin())[0], whole],
	[rows(name)[0], (v) => [v]],
	[rows(model, twin())[0], (v) => [v]],
	[rows(effort, twin({ kind: 'enum' }))[0], (v) => (v === 'low' || v === 'high' ? [v] : [undefined, v])],
	...(['flag', 'number', 'string'] as const).map((kind): [ReturnType<typeof rows>[0], (v: string) => [unknown?, string?]] => [
		rows([], [env({ kind })])[0], (v) => [undefined, v]
	])
];

// A value goes to one place and is read back from there: the key in the key's own type, or the
// variable when the key would refuse it or there is none. What the row cannot hold unsets it. Nothing
// else changes, and an empty `env` goes away. Every sort of row over ten stored keys, nine stored
// envs and eleven typed values.
it('keeps a value in one place', () => {
	const stored = [undefined, null, true, false, '', 'low', 'max', 7, 0, ['low']];
	const envs = [undefined, null, 'E', ['E'], {}, { E: 'max' }, { E: 'low', X: 'x' }, { E: '1' }, { E: 'On' }];
	const typed = ['', 'true', 'false', 'low', 'high', 'max', '7', '0', '-1.5', 'abc', 'Infinity'];
	for (const [n, [row, place]] of sorts.entries())
		for (const was of stored)
			for (const e of envs) {
				const own = row.loc === 'env' || row.envName;
				const vars = { ...(e && typeof e === 'object' && !Array.isArray(e) ? e : {}) } as Record<string, string>;
				const from: Blob = { keep: 1, ...(was === undefined ? {} : { k: was }), ...(e === undefined ? {} : { env: e }) };
				const before = text(from);
				const readable = { tristate: 'boolean', number: 'number' }[row.control as string];
				const held = row.loc === 'setting' && (typeof was === readable || (readable !== 'boolean' && typeof was === 'string'));
				const switched = own && readable === 'boolean' && vars.E;
				const shows = held ? String(was) : switched ? String(['1', 'On'].includes(vars.E)) : own ? (vars.E ?? '') : '';
				same([n, from], getKnob(from, row), shows);
				same([n, from], overriddenCount(from, [row, row]), shows === '' ? 0 : 2);
				for (const v of typed) {
					const [inKey, inEnv] = v === '' ? [] : place(v);
					const { E: _, ...others } = vars;
					const left = { ...others, ...(inEnv === undefined ? {} : { E: inEnv }) };
					const want: Blob = { keep: 1, k: row.loc === 'env' ? was : inKey, env: !own ? e : Object.keys(left).length ? left : undefined };
					const got = setKnob(from, row, v);
					same([n, from, v], got, want);
					same([n, from, v, 'read'], getKnob(got, row), String(inKey ?? inEnv ?? ''));
				}
				same([n, 'untouched'], text(from), before);
			}
	settle();
});

// A preset writes what the page's rows stand for and nothing else, an empty value unsetting; without
// a preset nothing changes. Every set of six rows with a preset that names everything.
it('applies a preset to the rows of the page', () => {
	const keys = ['a', 'b', 'c'].map((n) => key({ name: n, group: 'G' }));
	const vars = [env({ name: 'X' }), env({ name: 'Y' }), env({ name: 'A', settings_equiv: 'a' }), env({ name: 'M', settings_equiv: 'm' })];
	const all = rows(keys, vars);
	const stands: Record<string, [string?, string?]> = { 's:a': ['a', 'A'], 's:b': ['b'], 's:c': ['c'], 'e:X': [undefined, 'X'], 'e:Y': [undefined, 'Y'], 'e:M': ['m', 'M'] };
	same('rows', all.map((r) => r.id), Object.keys(stands));
	const preset = { id: 'q', name: 'Q', description: '', settings: { a: false, b: '', c: ['x'], m: 'v', z: 1 }, env: { X: '1', Y: '', A: '1', M: 'w', Z: '1' } };
	const was: Blob = { a: true, b: true, env: { Y: 'y' } };
	for (let set = 0; set < 64; set++) {
		const page = all.filter((_, i) => set & (1 << i));
		const [names, envNames] = [0, 1].map((at) => page.flatMap((r) => stands[r.id][at] ?? []));
		same(set, [knobKeyNames(page), knobEnvNames(page)], [names, envNames]);
		const pick = (from: Blob, own: string[]) => Object.fromEntries(Object.entries(from).filter(([k]) => own.includes(k)));
		const merged = (a: Blob, b: Blob) => Object.fromEntries(Object.entries({ ...a, ...b }).filter(([, v]) => v !== ''));
		const inEnv = merged({ Y: 'y' }, pick(preset.env, envNames));
		const want = { ...merged({ a: true, b: true }, pick(preset.settings, names)), ...(Object.keys(inEnv).length ? { env: inEnv } : {}) };
		same(set, applyPreset(was, preset, page), want);
		same(set, applyPreset(was, undefined, page), was);
	}
	settle();
});
