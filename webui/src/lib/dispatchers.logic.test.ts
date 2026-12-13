import { describe, expect, it } from 'vitest';
import { dispatcherColumns, enrolledLifetime, keyExpiry, permanentChoice } from './dispatchers.logic.ts';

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
		const me = { can_provision: true, sign_in: true, full_scopes: true };
		expect(permanentChoice(me)).toEqual({ available: true, preselect: true, refusal: null });
	});

	it('names the condition that fails', () => {
		const refusal = (sign_in: boolean, full_scopes: boolean) =>
			permanentChoice({ can_provision: false, sign_in, full_scopes }).refusal;
		expect(refusal(false, true)).toBe('not_sign_in');
		expect(refusal(true, false)).toBe('missing_scopes');
		expect(refusal(false, false)).toBe('both');
	});

	it('withholds it before /me answers', () => {
		expect(permanentChoice(undefined)).toEqual({ available: false, preselect: false, refusal: null });
	});
});

describe('enrolledLifetime', () => {
	const at = '2027-01-11T03:52:50Z';

	it('is permanent only when ticked and allowed', () => {
		expect(enrolledLifetime({ can_provision: true, key_expires_at: at }, true)).toEqual({ kind: 'permanent' });
		expect(enrolledLifetime({ can_provision: false, key_expires_at: at }, true)).toEqual({ kind: 'expires', at });
	});

	it('never expires when the session key never does, even when it may not provision', () => {
		expect(enrolledLifetime({ can_provision: false, key_expires_at: null }, false)).toEqual({ kind: 'never' });
	});

	it('expires with the session key otherwise', () => {
		expect(enrolledLifetime({ can_provision: true, key_expires_at: at }, false)).toEqual({ kind: 'expires', at });
	});

	it('says nothing before /me answers', () => {
		expect(enrolledLifetime(undefined, false)).toBeNull();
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
