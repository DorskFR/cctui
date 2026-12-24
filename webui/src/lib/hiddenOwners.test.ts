import { describe, expect, it } from 'vitest';
import type { HiddenOwner } from '@bindings/HiddenOwner';
import {
	canHideUser,
	isHiddenOwner,
	isHiddenSession,
	visibleSessions
} from './hiddenOwners';

const owners: HiddenOwner[] = [
	{ kind: 'machine', target_id: 'm-zed', label: 'zed' },
	{ kind: 'user', target_id: 'u-bob', label: 'bob' },
	{ kind: 'machine', target_id: 'm-alpha', label: null }
];

describe('isHiddenOwner', () => {
	it('matches on kind and id together', () => {
		expect(isHiddenOwner(owners, 'user', 'u-bob')).toBe(true);
		expect(isHiddenOwner(owners, 'machine', 'u-bob')).toBe(false);
		expect(isHiddenOwner(owners, 'user', 'u-amy')).toBe(false);
	});

	it('treats a list not loaded yet as nothing hidden', () => {
		expect(isHiddenOwner(undefined, 'machine', 'm-zed')).toBe(false);
	});
});

describe('canHideUser', () => {
	it('refuses the viewer’s own user', () => {
		expect(canHideUser('u-me', 'u-me')).toBe(false);
	});

	it('allows any other user', () => {
		expect(canHideUser('u-me', 'u-bob')).toBe(true);
	});

	it('refuses while the viewer is unknown', () => {
		expect(canHideUser(null, 'u-bob')).toBe(false);
		expect(canHideUser(undefined, 'u-bob')).toBe(false);
	});
});

describe('show hidden filtering', () => {
	const rows = [{ id: 'a' }, { id: 'b', hidden: true }, { id: 'c', hidden: false }];

	it('drops hidden rows while Show hidden is off', () => {
		expect(visibleSessions(rows, false).map((s) => s.id)).toEqual(['a', 'c']);
	});

	it('keeps hidden rows while Show hidden is on', () => {
		expect(visibleSessions(rows, true).map((s) => s.id)).toEqual(['a', 'b', 'c']);
	});

	it('marks only rows the server flagged hidden', () => {
		expect(rows.map(isHiddenSession)).toEqual([false, true, false]);
	});
});
