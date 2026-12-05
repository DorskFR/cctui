// @vitest-environment happy-dom
import { describe, expect, it } from 'vitest';
import { ApiError } from './api';
import { needsSignInAgain, passkeyDismissed, passkeyTimedOut } from './passkeys';

describe('passkeyDismissed', () => {
	it('treats a cancelled or aborted dialog as a choice', () => {
		expect(passkeyDismissed(new DOMException('no', 'NotAllowedError'))).toBe(true);
		expect(passkeyDismissed(new DOMException('no', 'AbortError'))).toBe(true);
	});

	it('reports everything else', () => {
		expect(passkeyDismissed(new DOMException('dup', 'InvalidStateError'))).toBe(false);
		expect(passkeyDismissed(new Error('boom'))).toBe(false);
	});
});

describe('passkeyTimedOut', () => {
	const notAllowed = new DOMException('no', 'NotAllowedError');

	it('tells a prompt that ran out its timeout from one the user closed', () => {
		expect(passkeyTimedOut(notAllowed, 300_000, 300_000)).toBe(true);
		expect(passkeyTimedOut(notAllowed, 59_500, 60_000)).toBe(true);
		expect(passkeyTimedOut(notAllowed, 4_000, 300_000)).toBe(false);
	});

	it('is never a timeout for other errors', () => {
		expect(passkeyTimedOut(new DOMException('no', 'AbortError'), 300_000, 300_000)).toBe(false);
		expect(passkeyTimedOut(new Error('boom'), 300_000, 300_000)).toBe(false);
	});
});

describe('needsSignInAgain', () => {
	it('is the refusal of a stale or narrower sign-in, never a logout', () => {
		expect(needsSignInAgain(new ApiError(403, 'sign in again'))).toBe(true);
		expect(needsSignInAgain(new ApiError(401, 'Unauthorized'))).toBe(false);
		expect(needsSignInAgain(new ApiError(400, 'challenge expired'))).toBe(false);
		expect(needsSignInAgain(new DOMException('no', 'NotAllowedError'))).toBe(false);
	});
});
