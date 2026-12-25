import { afterAll, expect, it } from 'vitest';
import {
	MSG_CATEGORIES,
	MSG_GROUPS,
	allFilter,
	defaultFilter,
	normalizeFilter,
	parseViewOpts,
	quickCategories,
	quickOn,
	quickPartial,
	withQuick
} from './filters';
import type { MsgCategory, QuickFilterId } from './types';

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

/** Every way to give each of `size` places one of `values`. */
function* rows<T>(values: readonly T[], size: number): Generator<T[]> {
	if (size === 0) yield [];
	else for (const row of rows(values, size - 1)) for (const v of values) yield [...row, v];
}

// A record, so that a category added to the type is missing here at compile time.
const GROUP_OF: Record<MsgCategory, string> = {
	assistant: 'assistant', thinking: 'assistant', redacted: 'assistant', attachment: 'assistant',
	user: 'user', context: 'user', poll: 'user', peer: 'user', system: 'user',
	tool: 'tools', mcp: 'tools', server_tool: 'tools', result: 'tools', server_result: 'tools', error: 'tools',
	marker: 'session', summary: 'session', compact: 'session', reset: 'session'
};
const ALL = Object.keys(GROUP_OF) as MsgCategory[];
const NOISE = ['mcp', 'marker'];
const shown = (f: Record<string, boolean>) => Object.keys(f).filter((c) => f[c]).sort();
const but = (...hidden: string[]) => ALL.filter((c) => !hidden.includes(c)).sort();

// Every kind of line has exactly one switch, in one group, and only the two noisy kinds start hidden.
it('has a switch for every kind of line', () => {
	same('categories', [...MSG_CATEGORIES].sort(), [...ALL].sort());
	for (const g of MSG_GROUPS) for (const c of g.categories) same(c, g.id, GROUP_OF[c]);
	same('default', shown(defaultFilter()), but(...NOISE));
	same('all', shown(allFilter(true)), but());
	same('none', shown(allFilter(false)), []);
	for (const f of [defaultFilter(), allFilter(true), allFilter(false)]) same('keys', Object.keys(f).sort(), [...ALL].sort());
	settle();
});

// A quick filter is on when all its members are, partial when some are, and switches its members and
// nothing else, leaving the old filter as it was. Every state of the members, the rest on or off.
it('switches a quick filter', () => {
	const members: Record<QuickFilterId, MsgCategory[]> = {
		assistant: ['assistant'], user: ['user'], tools: ALL.filter((c) => GROUP_OF[c] === 'tools')
	};
	for (const id of Object.keys(members) as QuickFilterId[]) {
		const own = members[id];
		same(id, [...quickCategories(id)].sort(), [...own].sort());
		for (const rest of [true, false])
			for (const states of rows([true, false], own.length)) {
				const f = { ...allFilter(rest), ...Object.fromEntries(own.map((c, i) => [c, states[i]])) };
				const before = JSON.stringify(f);
				const on = states.filter(Boolean).length;
				same([id, states], [quickOn(f, id), quickPartial(f, id)], [on === own.length, on > 0 && on < own.length]);
				for (const to of [true, false]) same([id, states, to], withQuick(f, id, to), { ...f, ...Object.fromEntries(own.map((c) => [c, to])) });
				same([id, 'old'], JSON.stringify(f), before);
			}
	}
	settle();
});

// What is stored comes back; a kind that is missing, unknown or no true/false gets its default. Every
// pair of kinds, each in five states.
it('reads a stored filter', () => {
	const states = [true, false, undefined, null, 1];
	for (const a of ALL)
		for (const b of ALL)
			for (const [x, y] of rows<unknown>(states, 2)) {
				if (a === b) continue;
				const want = defaultFilter();
				if (typeof x === 'boolean') want[a] = x;
				if (typeof y === 'boolean') want[b] = y;
				const raw = { [a]: x, [b]: y, odd: false };
				same(raw, normalizeFilter(raw), want);
				same(raw, parseViewOpts(JSON.stringify({ msgFilter: raw })).msgFilter, want);
			}
	settle();
});

// In the old three-state filter `exclude` hides, and one `include` anywhere hides every old kind that is
// not included; kinds born later take the switch they were split from, else their default. Every filled
// form of the eight old switches, and every form of four with some missing.
it('reads the old filter', () => {
	const heirs: Record<string, MsgCategory[]> = {
		assistant: ['assistant'], thinking: ['thinking', 'redacted'], user: ['user', 'poll'], system: ['system'],
		tool: ['tool'], mcp: ['mcp'], result: ['result'], summary: ['summary']
	};
	const keys = Object.keys(heirs);
	const check = (names: string[], states: (string | undefined)[]) => {
		const raw = Object.fromEntries(names.map((k, i) => [k, states[i]]));
		if (!states.some(Boolean)) return;
		const only = states.includes('include');
		const want = defaultFilter();
		names.forEach((k, i) => {
			if (states[i]) for (const c of heirs[k]) want[c] = states[i] === 'include' || (states[i] === 'off' && !only);
		});
		same(raw, normalizeFilter(raw), want);
	};
	for (const states of rows(['off', 'include', 'exclude'], 8)) check(keys, states);
	for (const from of [0, 4]) for (const states of rows([undefined, 'off', 'include', 'exclude'], 4)) check(keys.slice(from, from + 4), states);
	settle();
});

// Whatever is in the store, the reader gets a whole view: broken text falls back to the defaults, the
// new filter goes before the old one, and only a finite number is a width.
it('survives a broken store', () => {
	const fresh = { msgFilter: defaultFilter(), prettyJson: true, prettyDiff: true, prettyTables: true, paneWidth: null };
	for (const raw of ['', ' ', '{', 'null', '0', 'true', '[]', '"é"', '{}', '{"msgFilter":null}', '{"msgFilter":"off"}', '{"msgFilter":[]}', '{"typeFilter":7}'])
		same(raw, parseViewOpts(raw), fresh);
	for (const [width, want] of [['640', 640], ['0', 0], ['0.5', 0.5], ['1e999', null], ['"640"', null], ['null', null], ['[]', null], ['true', null]] as const)
		same(width, parseViewOpts(`{"paneWidth":${width},"prettyJson":false}`), { ...fresh, paneWidth: want });
	const both = '{"typeFilter":{"user":"exclude"},"msgFilter":{"tool":false}}';
	same(both, shown(parseViewOpts(both).msgFilter), but(...NOISE, 'tool'));
	same('old', shown(parseViewOpts('{"typeFilter":{"user":"exclude"}}').msgFilter), but(...NOISE, 'user', 'poll'));
	settle();
});
