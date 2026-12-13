import { describe, expect, it } from 'vitest';
import { dispatcherColumns, keyExpiry, permanentChoice } from './dispatchers.logic.ts';

describe('keyExpiry', () => {
	const now = Date.parse('2027-01-01T00:00:00Z');

	it('reads a key without an expiry as permanent', () => {
		expect(keyExpiry(null, now)).toEqual({ state: 'never' });
	});

	it('reads a future expiry as expiring and keeps the instant', () => {
		const at = '2027-01-31T00:00:00Z';
		expect(keyExpiry(at, now)).toEqual({ state: 'expiring', at });
	});

	it('reads an expiry at or before now as expired', () => {
		expect(keyExpiry('2027-01-01T00:00:00Z', now).state).toBe('expired');
		expect(keyExpiry('2026-12-01T00:00:00Z', now).state).toBe('expired');
	});
});

describe('permanentChoice', () => {
	it('offers and preselects a permanent key when the session may provision', () => {
		expect(permanentChoice(true)).toEqual({ available: true, preselect: true });
	});

	it('withholds it when the session may not, or before /me answers', () => {
		expect(permanentChoice(false)).toEqual({ available: false, preselect: false });
		expect(permanentChoice(undefined)).toEqual({ available: false, preselect: false });
	});
});

describe('dispatcherColumns', () => {
	const cols = dispatcherColumns();
	const byKey = Object.fromEntries(cols.map((c) => [c.key, c]));

	it('stacks every column into a card on a narrow screen, titled by the name', () => {
		expect(cols.every((c) => c.role !== undefined)).toBe(true);
		expect(byKey.name.role).toBe('title');
		expect(byKey.name.hideBelow).toBeUndefined();
		expect(byKey.name.width).toBeUndefined();
	});

	it('keeps the expiry and status on a narrow card and drops only key and last seen', () => {
		expect(byKey.expires.hideBelow).toBeUndefined();
		expect(byKey.status.hideBelow).toBeUndefined();
		const hidden = cols.filter((c) => c.hideBelow).map((c) => c.key);
		expect(hidden).toEqual(['key', 'seen']);
	});
});
