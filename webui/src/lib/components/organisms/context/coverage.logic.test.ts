import { describe, expect, it } from 'vitest';
import type { ContextItem } from '@bindings/ContextItem';
import type { ContextMatch } from '@bindings/ContextMatch';
import type { MachineGroup } from '@bindings/MachineGroup';
import { emptyMatch } from './context.logic';
import {
	ALL,
	appliedTo,
	coverMachine,
	coverTarget,
	filterCounts,
	matchesQuery,
	membersOf,
	ownersOf,
	MINE,
	reachedMachines,
	sortItems,
	stepEntry,
	targetsOf,
	visibleItems,
	type World
} from './coverage.logic';

const group = (id: string, name: string, machine_ids: string[], user_id = 'alice'): MachineGroup => ({
	id,
	user_id,
	name,
	machine_ids,
	created_at: '2026-11-01T00:00:00Z',
	updated_at: '2026-11-01T00:00:00Z'
});

const world: World = {
	me: 'alice',
	machines: [
		{ id: 'box-a', owner: 'alice', name: 'box-a', online: true },
		{ id: 'box-b', owner: 'alice', name: 'box-b', online: false },
		{ id: 'worker-1', owner: 'alice', name: 'worker-1', online: true },
		{ id: 'bob-pc', owner: 'bob', name: 'bob-pc', online: true }
	],
	groups: [group('g-workers', 'Workers', ['worker-1']), group('g-team', 'Team', ['box-a', 'bob-pc'])]
};

let n = 0;
const item = (match: Partial<ContextMatch> = {}, over: Partial<ContextItem> = {}): ContextItem => ({
	id: `i-${++n}`,
	user_id: 'alice',
	kind: 'memory',
	name: `entry-${n}`,
	title: `Entry ${n}`,
	body: 'text',
	scope: 'user',
	scope_ref: null,
	match: { ...emptyMatch(), ...match },
	tags: [],
	enabled: true,
	must_deliver: false,
	version: 1,
	pending: null,
	created_by_session: null,
	updated_by_session: null,
	created_at: '2026-11-01T00:00:00Z',
	updated_at: '2026-11-01T00:00:00Z',
	...over
});

describe('targetsOf', () => {
	it('names the built-in group of the reach when nothing narrower is picked', () => {
		expect(targetsOf(emptyMatch())).toEqual([MINE]);
		expect(targetsOf({ ...emptyMatch(), reach: 'all_users' })).toEqual([ALL]);
	});
	it('lists groups then machines otherwise', () => {
		expect(targetsOf({ ...emptyMatch(), groups: ['g-workers'], machines: ['box-a'] })).toEqual([
			'g-workers',
			'box-a'
		]);
	});
});

describe('membersOf', () => {
	it('resolves the built-ins from the machine list and groups from their ids', () => {
		expect(membersOf(MINE, world)).toEqual(['box-a', 'box-b', 'worker-1']);
		expect(membersOf(ALL, world)).toHaveLength(4);
		expect(membersOf('g-workers', world)).toEqual(['worker-1']);
		expect(membersOf('nope', world)).toEqual([]);
	});
});

describe('coverMachine', () => {
	it('reaches only the owner machines under the default reach', () => {
		const mine = item();
		expect(coverMachine(mine, 'box-a', world)).toEqual({ how: 'group', via: MINE });
		expect(coverMachine(mine, 'bob-pc', world)).toBeNull();
	});
	it('reaches every machine with the all-users reach', () => {
		const wide = item({ reach: 'all_users' });
		expect(coverMachine(wide, 'bob-pc', world)).toEqual({ how: 'group', via: ALL });
	});
	it('tells a direct pick from a group membership', () => {
		const it_ = item({ machines: ['box-b'], groups: ['g-workers'] });
		expect(coverMachine(it_, 'box-b', world)).toEqual({ how: 'direct', via: 'box-b' });
		expect(coverMachine(it_, 'worker-1', world)).toEqual({ how: 'group', via: 'g-workers' });
		expect(coverMachine(it_, 'box-a', world)).toBeNull();
	});
	it('keeps the owner check for group members of another user', () => {
		const team = item({ groups: ['g-team'] });
		expect(coverMachine(team, 'box-a', world)).toEqual({ how: 'group', via: 'g-team' });
		expect(coverMachine(team, 'bob-pc', world)).toBeNull();
		expect(coverMachine({ ...team, match: { ...team.match, reach: 'all_users' } }, 'bob-pc', world)).toEqual({
			how: 'group',
			via: 'g-team'
		});
	});
	it('falls back to the server-resolved members for a group it does not know', () => {
		const it_ = item({ groups: ['g-unknown'], group_machines: ['box-b'] });
		expect(coverMachine(it_, 'box-b', world)).toEqual({ how: 'group', via: 'g-unknown' });
	});
	it('knows nothing of a machine that is not listed', () => {
		expect(coverMachine(item(), 'gone', world)).toBeNull();
	});
});

describe('coverTarget', () => {
	it('is direct for a named target', () => {
		expect(coverTarget(item(), MINE, world)).toEqual({ how: 'direct', via: MINE });
		expect(coverTarget(item({ groups: ['g-workers'] }), 'g-workers', world)).toEqual({
			how: 'direct',
			via: 'g-workers'
		});
	});
	it('covers a group when every member is reached', () => {
		expect(coverTarget(item(), 'g-workers', world)).toEqual({ how: 'group', via: MINE });
		expect(coverTarget(item(), 'g-team', world)).toBeNull();
		expect(coverTarget(item({ machines: ['worker-1'] }), 'g-workers', world)).toEqual({
			how: 'group',
			via: 'worker-1'
		});
	});
	it('never covers an empty group', () => {
		const w = { ...world, groups: [group('g-empty', 'Empty', [])] };
		expect(coverTarget(item(), 'g-empty', w)).toBeNull();
	});
});

describe('appliedTo and reachedMachines', () => {
	it('counts what a target receives: enabled, not a prompt', () => {
		const items = [
			item(),
			item({}, { enabled: false }),
			item({}, { kind: 'prompt' }),
			item({ machines: ['box-b'] }),
			item({ groups: ['g-workers'] }, { kind: 'rule' })
		];
		expect(appliedTo(items, 'box-a', world).map((i) => i.id)).toEqual([items[0].id]);
		expect(appliedTo(items, 'worker-1', world).map((i) => i.id)).toEqual([items[0].id, items[4].id]);
		expect(appliedTo(items, 'bob-pc', world)).toEqual([]);
	});
	it('lists the machines an entry reaches', () => {
		expect(reachedMachines(item({ groups: ['g-team'] }), world).map((m) => m.id)).toEqual(['box-a']);
	});
});

describe('filters, search and sort', () => {
	const rows = [
		item({}, { name: 'zeta', kind: 'rule', version: 3, updated_at: '2026-11-03T00:00:00Z' }),
		item({}, { name: 'alpha', kind: 'memory', body: 'a much longer body', updated_at: '2026-11-05T00:00:00Z' }),
		item({}, { name: 'beta', kind: 'prompt', enabled: false, version: 7 }),
		item({ machines: ['box-b'] }, { name: 'gamma', kind: 'rule', pending: { ...({} as ContextItem), match: emptyMatch() } })
	];

	it('counts each filter', () => {
		expect(filterCounts(rows)).toEqual({ all: 4, enforced: 2, free: 1, prompt: 1, pending: 1, disabled: 1 });
	});

	it('searches slug, title and body', () => {
		expect(matchesQuery('ALPHA', rows[1])).toBe(true);
		expect(matchesQuery('longer', rows[1])).toBe(true);
		expect(matchesQuery('nothing', rows[1])).toBe(false);
		expect(matchesQuery('  ', rows[1])).toBe(true);
	});

	it('sorts enforced first then by slug, or by the picked column', () => {
		expect(sortItems(rows, 'enforced').map((i) => i.name)).toEqual(['gamma', 'zeta', 'alpha', 'beta']);
		expect(sortItems(rows, 'slug').map((i) => i.name)).toEqual(['alpha', 'beta', 'gamma', 'zeta']);
		expect(sortItems(rows, 'version')[0].name).toBe('beta');
		expect(sortItems(rows, 'size')[0].name).toBe('alpha');
		expect(sortItems(rows, 'updated')[0].name).toBe('alpha');
	});

	it('narrows to what a target receives', () => {
		const view = { filter: 'all' as const, q: '', target: 'box-a', sort: 'slug' as const };
		expect(visibleItems(rows, view, world).map((i) => i.name)).toEqual(['alpha', 'beta', 'zeta']);
		expect(visibleItems(rows, { ...view, target: 'box-b', filter: 'enforced' }, world).map((i) => i.name)).toEqual([
			'gamma',
			'zeta'
		]);
	});
});

describe('entries of several users', () => {
	const w: World = {
		me: 'alice',
		machines: [
			{ id: 'a1', owner: 'alice', name: 'a1', online: true },
			{ id: 'b1', owner: 'bob', name: 'b1', online: true }
		],
		groups: []
	};
	const of = (user_id: string) => ({ user_id, match: emptyMatch() });
	it("another user's default reach is not my machines", () => {
		expect(coverTarget(of('alice'), MINE, w)).toEqual({ how: 'direct', via: MINE });
		expect(coverTarget(of('bob'), MINE, w)).toBeNull();
		expect(coverMachine(of('bob'), 'b1', w)).not.toBeNull();
	});
	it('lists me first, then the others by name', () => {
		const items = [of('zoe'), of('bob'), of('alice'), of('bob')];
		expect(ownersOf(items, 'alice', (id) => id).map((o) => o.id)).toEqual(['alice', 'bob', 'zoe']);
	});
});

describe('stepEntry', () => {
	const rows = [{ id: 'a' }, { id: 'b' }, { id: 'c' }];
	it('walks the shown rows and stops at the ends', () => {
		expect(stepEntry(rows, null, 1)).toBe('a');
		expect(stepEntry(rows, null, -1)).toBe('c');
		expect(stepEntry(rows, 'a', 1)).toBe('b');
		expect(stepEntry(rows, 'c', 1)).toBeNull();
		expect(stepEntry([], 'a', 1)).toBeNull();
	});
});
