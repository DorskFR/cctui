import { describe, expect, it } from 'vitest';
import {
	ALL_SCOPES,
	delegable,
	filterByName,
	keyIcon,
	lacking,
	mayLaunch,
	scopeCells,
	splitRevoked,
	visibleRows
} from './access.logic';

const row = (id: string, revoked_at: string | null) => ({ id, revoked_at });

describe('scopeCells', () => {
	it('always returns every scope in ladder order', () => {
		expect(scopeCells([]).map((c) => c.name)).toEqual([...ALL_SCOPES]);
	});

	it('flags the granted ones and leaves the rest missing', () => {
		const cells = scopeCells(['dispatch', 'read']);
		expect(cells.filter((c) => c.granted).map((c) => c.name)).toEqual(['read', 'dispatch']);
		expect(cells.filter((c) => !c.granted).map((c) => c.name)).toEqual(['spawn', 'enroll', 'admin']);
	});

	it('ignores scopes outside the ladder', () => {
		expect(scopeCells(['read', 'nonsense']).filter((c) => c.granted)).toHaveLength(1);
	});
});

describe('splitRevoked', () => {
	it('groups revoked rows after the live ones, preserving order', () => {
		const rows = [row('a', null), row('b', '2026-01-01'), row('c', null)];
		const { active, revoked } = splitRevoked(rows);
		expect(active.map((r) => r.id)).toEqual(['a', 'c']);
		expect(revoked.map((r) => r.id)).toEqual(['b']);
	});

	it('hides the revoked group until the filter is on', () => {
		const rows = [row('a', null), row('b', '2026-01-01')];
		expect(visibleRows(rows, false).map((r) => r.id)).toEqual(['a']);
		expect(visibleRows(rows, true).map((r) => r.id)).toEqual(['a', 'b']);
	});
});

describe('filterByName', () => {
	it('matches case-insensitively and keeps everything on a blank query', () => {
		const users = [{ name: 'dorsk' }, { name: 'tmp-CI' }];
		expect(filterByName(users, 'ci')).toEqual([{ name: 'tmp-CI' }]);
		expect(filterByName(users, '  ')).toHaveLength(2);
	});
});

describe('row glyphs', () => {
	it('marks machine keys with a screen and everything else with a person', () => {
		expect(keyIcon('machine')).toBe('tv');
		expect(keyIcon('user')).toBe('user');
	});
});

describe('launch and delegation scopes', () => {
	it('a machine spawn needs spawn, a dispatch needs dispatch', () => {
		expect(mayLaunch(['read', 'spawn'], 'machine')).toBe(true);
		expect(mayLaunch(['read', 'spawn'], 'dispatch')).toBe(false);
		expect(mayLaunch(['read', 'dispatch'], 'machine')).toBe(false);
		expect(mayLaunch(['read', 'dispatch'], 'dispatch')).toBe(true);
		expect(mayLaunch(undefined, 'machine')).toBe(true);
	});

	it('a key never carries more than the ceiling or the sign-in', () => {
		const ceiling = new Set(['read', 'spawn', 'dispatch']);
		expect([...delegable(ceiling, ['read', 'dispatch', 'admin'])]).toEqual(['read', 'dispatch']);
		expect([...delegable(ceiling, undefined)]).toEqual(['read', 'spawn', 'dispatch']);
	});

	it('lists the ceiling scopes a key lacks, in ladder order', () => {
		expect(lacking(['read'], new Set(['dispatch', 'read', 'spawn']))).toEqual(['spawn', 'dispatch']);
		expect(lacking(['read', 'admin'], new Set(['read']))).toEqual([]);
	});
});
