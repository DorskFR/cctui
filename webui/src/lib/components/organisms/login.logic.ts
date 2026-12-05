import { passkeyDismissed, passkeyTimedOut } from '#lib/passkeys.ts';
import type { PasskeyAnswerOptions } from '#lib/auth.svelte.ts';
import type { PasskeyChallenge } from '@bindings/PasskeyChallenge';

export type PasskeyOutcome = 'signed-in' | 'quiet' | 'failed' | 'timed-out';

/** A failed automatic attempt stays quiet: only a click earns an error. A
 *  dismissed dialog is a choice, never an error. */
export async function runPasskeyAttempt(
	login: () => Promise<boolean>,
	userInitiated: boolean
): Promise<PasskeyOutcome> {
	try {
		if (await login()) return 'signed-in';
	} catch (e) {
		if (passkeyDismissed(e)) return 'quiet';
	}
	return userInitiated ? 'failed' : 'quiet';
}

export type AutoPrompt = 'modal' | 'conditional' | 'none';

/** A modal prompt without user activation hangs or is refused on mobile, so
 *  an untouched page offers the key from autofill instead. */
export function autoPrompt(wanted: boolean, hasBeenActive: boolean, autofill: boolean): AutoPrompt {
	if (wanted && hasBeenActive) return 'modal';
	return autofill ? 'conditional' : 'none';
}

export const AUTO_PROMPT_TIMEOUT_MS = 60_000;
export const DEFAULT_PROMPT_TIMEOUT_MS = 300_000;
/** Below the server's ceremony lifetime of five minutes. */
export const CHALLENGE_FRESH_MS = 4 * 60_000;
/** How long a new request waits for an aborted one to let go of the authenticator. */
export const SETTLE_MS = 500;

export type PasskeyDeps = {
	challenge: () => Promise<PasskeyChallenge | null>;
	answer: (challenge: PasskeyChallenge, opts: PasskeyAnswerOptions) => Promise<boolean>;
	now?: () => number;
};

type Pending = { controller: AbortController; settled: Promise<void> };

const settleWithin = (p: Promise<void>, ms: number) =>
	Promise.race([p, new Promise<void>((r) => setTimeout(r, ms))]);

/** Owns the one passkey request the browser allows at a time. A new request
 *  always aborts the pending one, waits for it to settle, and then opens its
 *  own, so a tap is never locked out by an earlier prompt that never showed. */
export class PasskeySignIn {
	private pending: Pending | null = null;
	private ready: { challenge: PasskeyChallenge; at: number } | null = null;
	private disposed = false;
	private refresh: ReturnType<typeof setTimeout> | undefined;
	private readonly now: () => number;

	constructor(private readonly deps: PasskeyDeps) {
		this.now = deps.now ?? Date.now;
	}

	/** Fetch a challenge ahead of the tap, so `modal` can open the prompt
	 *  inside the tap's user activation. */
	async prefetch(): Promise<void> {
		try {
			const challenge = await this.deps.challenge();
			if (!challenge || this.disposed) return;
			this.ready = { challenge, at: this.now() };
			clearTimeout(this.refresh);
			this.refresh = setTimeout(() => void this.prefetch(), CHALLENGE_FRESH_MS);
		} catch {
			/* the tap fetches its own */
		}
	}

	private take(): PasskeyChallenge | null {
		const ready = this.ready;
		this.ready = null;
		clearTimeout(this.refresh);
		return ready && this.now() - ready.at < CHALLENGE_FRESH_MS ? ready.challenge : null;
	}

	private begin(): { controller: AbortController; previous: Pending | null; done: () => void } {
		const previous = this.pending;
		previous?.controller.abort();
		const controller = new AbortController();
		let done!: () => void;
		const settled = new Promise<void>((r) => (done = r));
		const mine = { controller, settled };
		this.pending = mine;
		return {
			controller,
			previous,
			done: () => {
				if (this.pending === mine) this.pending = null;
				done();
			}
		};
	}

	/** Offer the key from the token field's autocomplete. Resolves only if the
	 *  user picks it; a failure leaves the form as it was. */
	async conditional(): Promise<void> {
		const { controller, previous, done } = this.begin();
		try {
			if (previous) await settleWithin(previous.settled, SETTLE_MS);
			const challenge = await this.deps.challenge();
			if (!challenge || controller.signal.aborted) return;
			await this.deps.answer(challenge, { mediation: 'conditional', signal: controller.signal });
		} catch {
			/* autofill never interrupts */
		} finally {
			done();
		}
	}

	/** Open the modal prompt. With a prefetched challenge and nothing pending,
	 *  the browser is asked before the first await. */
	async modal(userInitiated: boolean): Promise<PasskeyOutcome> {
		const { controller, previous, done } = this.begin();
		const timeout = userInitiated ? undefined : AUTO_PROMPT_TIMEOUT_MS;
		let started: number | undefined;
		let limit = DEFAULT_PROMPT_TIMEOUT_MS;
		try {
			if (previous) await settleWithin(previous.settled, SETTLE_MS);
			const challenge = this.take() ?? (await this.deps.challenge());
			if (controller.signal.aborted) return 'quiet';
			if (!challenge) return userInitiated ? 'failed' : 'quiet';
			limit = timeout ?? challengeTimeout(challenge);
			started = this.now();
			if (await this.deps.answer(challenge, { signal: controller.signal, timeout })) return 'signed-in';
		} catch (e) {
			if (controller.signal.aborted) return 'quiet';
			if (started !== undefined && passkeyTimedOut(e, this.now() - started, limit)) return 'timed-out';
			if (passkeyDismissed(e)) return 'quiet';
		} finally {
			done();
			if (!this.disposed && !this.ready) void this.prefetch();
		}
		return controller.signal.aborted || !userInitiated ? 'quiet' : 'failed';
	}

	dispose(): void {
		this.disposed = true;
		this.ready = null;
		clearTimeout(this.refresh);
		this.pending?.controller.abort();
		this.pending = null;
	}
}

function challengeTimeout(challenge: PasskeyChallenge): number {
	const t = (challenge.options as { publicKey?: { timeout?: unknown } }).publicKey?.timeout;
	return typeof t === 'number' && t > 0 ? t : DEFAULT_PROMPT_TIMEOUT_MS;
}
