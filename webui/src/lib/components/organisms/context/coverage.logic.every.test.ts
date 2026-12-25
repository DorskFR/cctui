import { afterAll, expect, it } from 'vitest';
import type { ContextItem } from '@bindings/ContextItem';
import type { ContextMatch } from '@bindings/ContextMatch';
import {
	ALL,
	FILTERS,
	MINE,
	SORTS,
	appliedTo,
	coverMachine,
	coverTarget,
	filterCounts,
	membersOf,
	ownersOf,
	passes,
	reachedMachines,
	sortItems,
	stepEntry,
	targetsOf,
	visibleItems,
	type World
} from './coverage.logic';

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

const pick = <T>(of: readonly T[], set: number) => of.filter((_, i) => set & (1 << i));
const MACHINES = ['a1', 'a2', 'b1'];
const owner = (machine: string) => (machine[0] === 'a' ? 'alice' : 'bob');
/** Group, its machines, and whether the page knows it; the item brings the machines of one it does not. */
const GROUPS: Record<string, string[]> = { own: ['a1', 'a2'], mixed: ['a1', 'b1'], empty: [], foreign: ['a2'] };
const world = (me: string | null) => ({
	me,
	machines: MACHINES.map((id) => ({ id, owner: owner(id), name: id, online: true })),
	groups: ['own', 'mixed', 'empty'].map((id) => ({ id, machine_ids: GROUPS[id] }))
}) as unknown as World;

// An entry reaches its owner's machines, or everybody's when it says so, and of these only the ones
// it names, by themselves or by a group; a note never leaves its owner's. A target is covered when the entry names it or reaches all of
// its machines, never when it has none; "mine" of someone else is not mine. Every set of three
// machines and four groups, both reaches, both owners, three readers, every target.
it('says what an entry covers', () => {
	for (const me of ['alice', 'bob', null]) {
		const w = world(me);
		const members = (t: string) => (t === ALL ? MACHINES : t === MINE ? MACHINES.filter((x) => owner(x) === me) : t === 'foreign' ? [] : GROUPS[t]);
		for (const t of [MINE, ALL, 'own', 'mixed', 'empty', 'gone']) same([me, t], membersOf(t, w), t === 'gone' ? [] : members(t));
		for (const user_id of ['alice', 'bob'])
			for (const reach of ['owner', 'all_users'] as const)
				for (let m = 0; m < 8; m++)
					for (let g = 0; g < 16; g++) {
						const [machines, groups] = [pick(MACHINES, m), pick(Object.keys(GROUPS), g)];
						const match = { reach, machines, groups, group_machines: GROUPS.foreign } as unknown as ContextMatch;
						const item = { user_id, match, enabled: true, kind: 'rule' } as ContextItem;
						const input = [me, user_id, reach, machines, groups];
						const builtin = reach === 'owner' ? MINE : ALL;
						const wide = machines.length + groups.length === 0;
						same(input, targetsOf(match), wide ? [builtin] : [...groups, ...machines]);
						const via = (x: string) => {
							if (reach === 'owner' && owner(x) !== user_id) return null;
							if (machines.includes(x)) return { how: 'direct', via: x };
							const by = wide ? builtin : groups.find((name) => GROUPS[name].includes(x));
							return by ? { how: 'group', via: by } : null;
						};
						for (const x of MACHINES) same([input, x], coverMachine(item, x, w), via(x));
						same([input, 'gone'], coverMachine(item, 'gone', w), null);
						same(input, reachedMachines(item, w).map((x) => x.id), MACHINES.filter(via));
						const note = { ...item, kind: 'memory' };
						same([input, 'note'], reachedMachines(note, w).map((x) => x.id), MACHINES.filter((x) => owner(x) === user_id && via(x)));
						for (const t of [MINE, ALL, 'own', 'mixed', 'empty', ...MACHINES]) {
							const named = targetsOf(match).includes(t) && (t !== MINE || user_id === me);
							const list = MACHINES.includes(t) ? [t] : members(t);
							const all = list.length > 0 && list.every(via);
							const want = named ? { how: 'direct', via: t } : !all ? null : MACHINES.includes(t) ? via(t) : { how: 'group', via: via(list[0])?.via };
							same([input, t], coverTarget(item, t, w), want);
							same([input, t], appliedTo([item, { ...item, enabled: false }, { ...item, kind: 'prompt' }], t, w).length, want ? 1 : 0);
						}
					}
	}
	settle();
});

const entry = (name: string, kind: string, over: object) =>
	({ name, kind, title: `T ${name}`, body: 'x', enabled: true, pending: null, version: 1, updated_at: '1', user_id: 'alice', match: { reach: 'owner', machines: [], groups: [] }, ...over }) as unknown as ContextItem;
const ENTRIES = [
	entry('a', 'memory', { version: 2 }), entry('b', 'rule', { body: 'éé', updated_at: '2' }), entry('c', 'prompt', { enabled: false, body: 'xxx' }),
	entry('d', 'rule', { pending: {}, version: 2 }), entry('e', 'memory', { user_id: 'bob', updated_at: '2' })
];

// Each filter keeps its entries, each column has one order with the name last, and the shown list is
// both, for the target and the search; the count of a filter is what it keeps. Every order of up to
// four of five entries.
it('filters and sorts the list', () => {
	const keeps: Record<string, string> = { all: 'abcde', enforced: 'bd', free: 'ae', prompt: 'c', pending: 'd', disabled: 'c' };
	const order: Record<string, string> = { enforced: 'bdace', slug: 'abcde', version: 'adbce', size: 'bcade', updated: 'beacd' };
	const w = world('alice');
	const text = (list: readonly ContextItem[]) => list.map((i) => i.name).join('');
	const walk = (list: ContextItem[]) => {
		const has = (names: string) => [...names].filter((n) => list.some((i) => i.name === n)).join('');
		same(text(list), filterCounts(list), Object.fromEntries(FILTERS.map((f) => [f, has(keeps[f]).length])));
		for (const sort of SORTS) same([text(list), sort], text(sortItems(list, sort)), has(order[sort]));
		for (const filter of FILTERS)
			for (const [q, found] of [['', 'abcde'], [' T B ', 'b'], ['XXX', 'c'], ['nothing', '']])
				for (const [target, covered] of [[null, 'abcde'], ['a1', 'abcd'], ['b1', 'e']] as const) {
					const want = [...order.version].filter((n) => [keeps[filter], found, covered].every((s) => s.includes(n))).join('');
					same([text(list), filter, q, target], text(visibleItems(list, { filter, q, target, sort: 'version' }, w)), has(want));
				}
		if (list.length < 4) for (const i of ENTRIES) if (!list.includes(i)) walk([...list, i]);
	};
	walk([]);
	same('unknown filter', passes('odd' as 'all', ENTRIES[0]), true);
	settle();
});

// Owners once each, the reader first, then by name; a step goes one row on and stops at the ends,
// and starts at the near end when nothing is chosen.
it('lists owners and steps through rows', () => {
	const name: Record<string, string> = { u1: 'zoe', u2: 'bob', u3: 'ann' };
	const walk = (list: string[]) => {
		for (const me of ['u1', 'u2', null]) {
			const want = ['u1', 'u2', 'u3'].filter((u) => list.includes(u)).sort((a, b) => (a === me ? -1 : b === me ? 1 : name[a] < name[b] ? -1 : 1));
			same([list, me], ownersOf(list.map((user_id) => ({ user_id })), me, (id) => name[id]), want.map((id) => ({ id, name: name[id] })));
		}
		if (list.length < 4) for (const u of Object.keys(name)) walk([...list, u]);
	};
	walk([]);
	for (const rows of ['', 'a', 'ab', 'abc'])
		for (const at of ['a', 'b', 'c', 'x', null]) {
			const i = at ? rows.indexOf(at) : -1;
			const list = [...rows].map((id) => ({ id }));
			same([rows, at], stepEntry(list, at, 1), rows[i + 1] ?? null);
			same([rows, at], stepEntry(list, at, -1), (i < 0 ? rows.at(-1) : rows[i - 1]) ?? null);
		}
	settle();
});
