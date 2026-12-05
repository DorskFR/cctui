/** A closed system dialog, or one we aborted, is never an error. */
export function passkeyDismissed(e: unknown): boolean {
	return e instanceof DOMException && (e.name === 'NotAllowedError' || e.name === 'AbortError');
}

/** WebAuthn reports a timeout and a dismissal with the same `NotAllowedError`;
 *  only the time the prompt stayed open tells them apart. */
export function passkeyTimedOut(e: unknown, elapsedMs: number, timeoutMs: number): boolean {
	return e instanceof DOMException && e.name === 'NotAllowedError' && elapsedMs >= timeoutMs * 0.9;
}

/** Adding a passkey was refused until the person signs in again. */
export function needsSignInAgain(e: unknown): boolean {
	return e instanceof Error && (e as Error & { status?: unknown }).status === 403;
}
