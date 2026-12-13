import { describe, expect, it } from 'vitest';
import {
	dispatcherColumns,
	enrolledLifetime,
	formatExpiry,
	keyExpiry,
	livenessLabel,
	livenessTone,
	permanentChoice,
	relativeLabel
} from './dispatchers.logic.ts';
import type { UserDispatcher } from '#lib/queries/index.ts';

describe('keyExpiry', () => {
	const now = Date.parse('2027-01-01T00:00:00Z');

	it('reads a key without an expiry as permanent', () => {
		expect(keyExpiry(null, now)).toEqual({ state: 'never' });
	});

	it('reads a future expiry as expiring and keeps the instant', () => {
		const at = '2027-01-31T00:00:00Z';
		expect(keyExpiry(at, now)).toEqual({ state: 'expiring', at });
	});

	it('reads a missing or unparsable expiry as unknown, not expiring', () => {
		expect(keyExpiry(undefined, now)).toEqual({ state: 'unknown' });
		expect(keyExpiry('not a date', now)).toEqual({ state: 'unknown' });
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

	it('names the enroll scope when the sign-in holds the whole ceiling but the account lacks it', () => {
		expect(permanentChoice({ can_provision: false, sign_in: true, full_scopes: true }).refusal).toBe(
			'missing_enroll'
		);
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

	it('gives every column a card role, the name titling the card and truncating in the table', () => {
		expect(cols.every((c) => c.role !== undefined)).toBe(true);
		expect(byKey.name.role).toBe('title');
		expect(byKey.name.truncate).toBe(true);
		expect(byKey.name.hideBelow).toBeUndefined();
		expect(byKey.name.width).toBeUndefined();
	});

	it('keeps the expiry and status on a narrow card and drops only key and last seen', () => {
		expect(byKey.expires.hideBelow).toBeUndefined();
		expect(byKey.status.hideBelow).toBeUndefined();
		expect(byKey.expires.role).toBe('meta');
		expect(byKey.status.role).toBe('meta');
		const hidden = cols.filter((c) => c.hideBelow).map((c) => c.key);
		expect(hidden).toEqual(['key', 'seen']);
	});

	it('labels the key on the card meta line, and gives it a fixed width the name can count on', () => {
		expect(byKey.key.role).toBe('meta');
		expect(byKey.key.width).toBe('10rem');
		expect(byKey.key.hideBelow).toBe('lg');
	});
});

describe('formatExpiry', () => {
	const at = '2027-01-11T03:52:50Z';

	const flat = (s: string) => s.replace(/\s/g, ' ');

	it('writes the date in the UI language and names the zone', () => {
		expect(flat(formatExpiry(at, 'en', 'UTC'))).toBe('Jan 11, 2027, 3:52 AM UTC');
		expect(flat(formatExpiry(at, 'fr', 'UTC'))).toBe('11 janv. 2027, 03:52 UTC');
		expect(flat(formatExpiry(at, 'en', 'Asia/Tokyo'))).toBe('Jan 11, 2027, 12:52 PM GMT+9');
	});

	it('never throws on a date it cannot read, and shows it as given', () => {
		expect(formatExpiry('2027-13-45T99:00:00Z', 'en')).toBe('2027-13-45T99:00:00Z');
		expect(relativeLabel('soon', Date.now(), 'en')).toBe('soon');
	});
});

describe('relativeLabel', () => {
	const now = Date.parse('2027-01-01T00:00:00Z');
	const at = (ms: number) => new Date(now + ms).toISOString();
	const label = (ms: number, locale: string) => relativeLabel(at(ms), now, locale).replace(/\s/g, ' ');
	const MIN = 60_000;
	const DAY = 86_400_000;

	it('reads like the rest of the UI in English', () => {
		expect(label(29 * DAY, 'en')).toBe('in 29d');
		expect(label(-MIN, 'en')).toBe('1m ago');
		expect(label(-20_000, 'en')).toBe('20s ago');
	});

	it('is written in French under the French UI', () => {
		expect(label(29 * DAY, 'fr')).toBe('dans 29 j');
		expect(label(-MIN, 'fr')).toBe('il y a 1 min');
	});

	it('rounds to the nearest unit and carries across boundaries', () => {
		expect(label(-(59 * MIN + 40_000), 'en')).toBe('1h ago');
		expect(label(23 * 60 * MIN + 40 * MIN, 'en')).toBe('in 1d');
	});

	it('clamps a past-only time at now when the server clock runs ahead', () => {
		expect(relativeLabel(at(2_000), now, 'en', { pastOnly: true })).toBe('0s ago');
		expect(label(2_000, 'en')).toBe('in 2s');
	});

	it('falls back to the date beyond a month', () => {
		expect(label(70 * DAY, 'fr')).toBe('12 mars 2027');
	});
});

describe('status of a dispatcher whose key expired', () => {
	const connected = { connected: true, liveness: 'online' } as UserDispatcher;

	it('says the key expired, in danger, even while its socket is still open', () => {
		expect(livenessLabel(connected, true)).toBe('key expired');
		expect(livenessTone(connected, true)).toBe('danger');
	});

	it('is the live status otherwise', () => {
		expect(livenessLabel(connected, false)).toBe('connected');
		expect(livenessTone(connected, false)).toBe('ok');
	});
});
