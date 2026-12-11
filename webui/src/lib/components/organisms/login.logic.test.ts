import { describe, expect, it, vi } from 'vitest';
import {
	getPasskey,
	startAutofill,
	type AuthenticationResponseJSON,
	type Authenticator,
	type RequestOptionsJSON
} from '@dorsk/kagi';
import {
	AUTO_PROMPT_TIMEOUT_MS,
	autoPrompt,
	CHALLENGE_FRESH_MS,
	PasskeySignIn,
	runPasskeyAttempt
} from './login.logic';
import type { PasskeyAnswerOptions } from '#lib/auth.svelte.ts';
import type { PasskeyChallenge } from '@bindings/PasskeyChallenge';

const resolves = (ok: boolean) => () => Promise.resolve(ok);
const rejects = (e: unknown) => () => Promise.reject(e);

describe('runPasskeyAttempt', () => {
	it('signs in whoever started the attempt', async () => {
		expect(await runPasskeyAttempt(resolves(true), false)).toBe('signed-in');
		expect(await runPasskeyAttempt(resolves(true), true)).toBe('signed-in');
	});

	it('keeps a failed automatic attempt quiet', async () => {
		expect(await runPasskeyAttempt(resolves(false), false)).toBe('quiet');
		expect(await runPasskeyAttempt(rejects(new Error('boom')), false)).toBe('quiet');
	});

	it('reports a failed attempt the user started', async () => {
		expect(await runPasskeyAttempt(resolves(false), true)).toBe('failed');
		expect(await runPasskeyAttempt(rejects(new Error('boom')), true)).toBe('failed');
	});

	it('never reports a dismissed dialog', async () => {
		const dismissed = new DOMException('closed', 'NotAllowedError');
		expect(await runPasskeyAttempt(rejects(dismissed), true)).toBe('quiet');
	});
});

describe('autoPrompt', () => {
	it('never opens the modal on a page the user has not touched', () => {
		expect(autoPrompt(true, false, true)).toBe('conditional');
		expect(autoPrompt(true, false, false)).toBe('none');
	});

	it('opens the modal once the page has user activation', () => {
		expect(autoPrompt(true, true, true)).toBe('modal');
		expect(autoPrompt(true, true, false)).toBe('modal');
	});

	it('only arms autofill when the server does not ask for the prompt', () => {
		expect(autoPrompt(false, true, true)).toBe('conditional');
		expect(autoPrompt(false, true, false)).toBe('none');
	});
});

describe('PasskeySignIn', () => {
	const ch = (ceremony: string, timeout = 300_000): PasskeyChallenge => ({
		ceremony,
		options: { publicKey: { challenge: 'x', timeout } }
	});

	const finish = async () => true;

	/** A prompt that only ends when aborted, like one the browser never showed. */
	const hangs = (_c: PasskeyChallenge, { signal }: PasskeyAnswerOptions) =>
		new Promise<boolean>((_, reject) =>
			signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')))
		);

	it('opens the prompt before the first await when a challenge was prefetched', async () => {
		const answer = vi.fn(async (_c: PasskeyChallenge, _o: PasskeyAnswerOptions) => true);
		const flow = new PasskeySignIn({ challenge: async () => ch('pre'), answer, finish });
		await flow.prefetch();
		const outcome = flow.modal(true);
		expect(answer).toHaveBeenCalledOnce();
		expect(answer.mock.calls[0]?.[0]).toEqual(ch('pre'));
		expect(await outcome).toBe('signed-in');
		flow.dispose();
	});

	it('a tap during a pending automatic attempt aborts it and starts a fresh request', async () => {
		let n = 0;
		const challenge = vi.fn(async () => ch(`c${++n}`));
		const signals: AbortSignal[] = [];
		const answer = vi.fn((c: PasskeyChallenge, opts: PasskeyAnswerOptions) => {
			if (opts.signal) signals.push(opts.signal);
			return answer.mock.calls.length === 1 ? hangs(c, opts) : Promise.resolve(true);
		});
		const flow = new PasskeySignIn({ challenge, answer, finish });

		const auto = flow.modal(false);
		await vi.waitFor(() => expect(answer).toHaveBeenCalledOnce());
		expect(answer.mock.calls[0]?.[1].timeout).toBe(AUTO_PROMPT_TIMEOUT_MS);

		const tap = flow.modal(true);
		expect(signals[0]?.aborted).toBe(true);
		expect(await auto).toBe('quiet');
		expect(await tap).toBe('signed-in');
		expect(answer).toHaveBeenCalledTimes(2);
		expect(answer.mock.calls[1]?.[0].ceremony).not.toBe(answer.mock.calls[0]?.[0].ceremony);
		expect(answer.mock.calls[1]?.[1].timeout).toBeUndefined();
		expect(signals[1]?.aborted).toBe(false);
		flow.dispose();
	});

	it('aborts the pending request on dispose', async () => {
		let signal: AbortSignal | undefined;
		const flow = new PasskeySignIn({
			challenge: async () => ch('c'),
			finish,
			answer: (c, opts) => {
				signal = opts.signal;
				return hangs(c, opts);
			}
		});
		const pending = flow.modal(true);
		await vi.waitFor(() => expect(signal).toBeDefined());
		flow.dispose();
		expect(signal?.aborted).toBe(true);
		expect(await pending).toBe('quiet');
	});

	it('reports a prompt that timed out, and keeps a dismissal quiet', async () => {
		let clock = 0;
		const notAllowed = new DOMException('denied', 'NotAllowedError');
		const closesAfter = (ms: number) => async () => {
			clock += ms;
			throw notAllowed;
		};
		const timedOut = new PasskeySignIn({ challenge: async () => ch('c', 300_000), answer: closesAfter(300_000), finish, now: () => clock });
		expect(await timedOut.modal(true)).toBe('timed-out');
		timedOut.dispose();

		const auto = new PasskeySignIn({ challenge: async () => ch('c', 300_000), answer: closesAfter(60_000), finish, now: () => clock });
		expect(await auto.modal(false)).toBe('timed-out');
		auto.dispose();

		const dismissed = new PasskeySignIn({ challenge: async () => ch('c', 300_000), answer: closesAfter(3_000), finish, now: () => clock });
		expect(await dismissed.modal(true)).toBe('quiet');
		dismissed.dispose();
	});

	it('fetches a fresh challenge when the prefetched one is near its expiry', async () => {
		let clock = 0;
		let n = 0;
		const answer = vi.fn(async (_c: PasskeyChallenge, _o: PasskeyAnswerOptions) => true);
		const flow = new PasskeySignIn({ challenge: async () => ch(`c${++n}`), answer, finish, now: () => clock });
		await flow.prefetch();
		clock += CHALLENGE_FRESH_MS;
		expect(await flow.modal(true)).toBe('signed-in');
		expect(answer.mock.calls[0]?.[0].ceremony).toBe('c2');
		flow.dispose();
	});

	it('reports a refused challenge only to a tap', async () => {
		const answer = vi.fn(async (_c: PasskeyChallenge, _o: PasskeyAnswerOptions) => true);
		const flow = new PasskeySignIn({ challenge: async () => null, answer, finish });
		expect(await flow.modal(false)).toBe('quiet');
		expect(await flow.modal(true)).toBe('failed');
		expect(answer).not.toHaveBeenCalled();
		flow.dispose();
	});
});

/** A browser that tears an aborted autofill request down a little later, as
 *  Firefox on Android does, and logs every request it opens. */
function browserStub() {
	const log: string[] = [];
	let autofillOpen = 0;
	let pick: (() => void) | null = null;
	const credential = { toJSON: () => ({ id: 'cred' }) };
	const prompts: Array<() => Promise<unknown>> = [];
	const credentials = {
		create: async () => null,
		get: (o?: CredentialRequestOptions) => {
			if (o?.mediation === 'conditional') {
				autofillOpen++;
				log.push('autofill');
				return new Promise((resolve, reject) => {
					pick = () => {
						autofillOpen--;
						resolve(credential);
					};
					o.signal?.addEventListener('abort', () =>
						setTimeout(() => {
							autofillOpen--;
							log.push('autofill settled');
							reject(new DOMException('aborted', 'AbortError'));
						}, 20)
					);
				});
			}
			log.push(autofillOpen ? 'prompt over autofill' : 'prompt');
			return (prompts.shift() ?? (async () => credential))();
		}
	} as unknown as Pick<CredentialsContainer, 'create' | 'get'>;
	const parsers = {
		isConditionalMediationAvailable: async () => true,
		parseRequestOptionsFromJSON: (json: unknown) => json as PublicKeyCredentialRequestOptions
	};
	const env: Authenticator = { credentials, parsers };
	return {
		env,
		log,
		pickFromAutofill: () => pick?.(),
		nextPrompt: (answer: () => Promise<unknown>) => prompts.push(answer)
	};
}

describe('PasskeySignIn on kagi', () => {
	const ch = (ceremony: string): PasskeyChallenge => ({
		ceremony,
		options: { publicKey: { challenge: 'x' } }
	});

	function signIn(refused = 0) {
		const browser = browserStub();
		const finished: string[] = [];
		const finish = vi.fn(async (c: PasskeyChallenge, _cred: AuthenticationResponseJSON) => {
			finished.push(c.ceremony);
			return finished.length > refused;
		});
		let n = 0;
		const flow = new PasskeySignIn({
			challenge: async () => ch(`c${++n}`),
			answer: async (c, { signal }) => {
				const credential = await getPasskey(c.options as RequestOptionsJSON, { signal }, browser.env);
				return credential ? finish(c, credential) : false;
			},
			finish,
			autofill: (start, done, failed) => startAutofill(start, done, failed, browser.env)
		});
		return { flow, finished, ...browser };
	}

	const autofills = (log: string[]) => log.filter((l) => l === 'autofill').length;
	const idle = () => new Promise((r) => setTimeout(r, 50));

	it('a_button_press_while_autofill_is_open_opens_one_prompt', async () => {
		const { flow, log, finished } = signIn();
		await flow.prefetch();
		flow.autofill();
		await vi.waitFor(() => expect(log).toEqual(['autofill']));

		expect(await flow.modal(true)).toBe('signed-in');
		expect(log).toEqual(['autofill', 'autofill settled', 'prompt']);
		expect(finished).toEqual(['c1']);

		await idle();
		expect(autofills(log)).toBe(1);
		flow.dispose();
	});

	it('opens the prompt before the first await when no autofill is open', async () => {
		const { flow, log } = signIn();
		await flow.prefetch();
		const outcome = flow.modal(true);
		expect(log).toEqual(['prompt']);
		expect(await outcome).toBe('signed-in');
		flow.dispose();
	});

	it('offers autofill again after a dismissed or refused button sign-in', async () => {
		const { flow, log, nextPrompt, finished } = signIn(1);
		flow.autofill();
		await vi.waitFor(() => expect(autofills(log)).toBe(1));

		nextPrompt(async () => {
			throw new DOMException('closed', 'NotAllowedError');
		});
		expect(await flow.modal(true)).toBe('quiet');
		await vi.waitFor(() => expect(autofills(log)).toBe(2));

		expect(await flow.modal(true)).toBe('failed');
		expect(finished).toHaveLength(1);
		await vi.waitFor(() => expect(autofills(log)).toBe(3));
		expect(log.filter((l) => l === 'prompt over autofill')).toEqual([]);
		flow.dispose();
	});

	it('signs in from autofill, and offers it again when the server refuses the key', async () => {
		const { flow, log, finished, pickFromAutofill } = signIn(1);
		flow.autofill();
		await vi.waitFor(() => expect(autofills(log)).toBe(1));
		pickFromAutofill();
		await vi.waitFor(() => expect(autofills(log)).toBe(2));
		pickFromAutofill();
		await vi.waitFor(() => expect(finished).toEqual(['c1', 'c2']));
		await idle();
		expect(autofills(log)).toBe(2);
		flow.dispose();
	});

	it('withdraws autofill when the page leaves', async () => {
		const { flow, log } = signIn();
		flow.autofill();
		await vi.waitFor(() => expect(autofills(log)).toBe(1));
		flow.dispose();
		await vi.waitFor(() => expect(log).toEqual(['autofill', 'autofill settled']));
		flow.autofill();
		await idle();
		expect(autofills(log)).toBe(1);
	});
});
