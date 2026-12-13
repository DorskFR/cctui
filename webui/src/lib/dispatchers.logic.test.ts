import { describe, expect, it } from 'vitest';
import { keyExpiry } from './dispatchers.logic.ts';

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
