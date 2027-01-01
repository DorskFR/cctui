// @vitest-environment happy-dom
import { beforeEach, describe, expect, it, vi } from 'vitest';

const { apiFetch, bootCapabilities, refreshCapabilities, getPasskey } = vi.hoisted(() => ({
	apiFetch: vi.fn<(url: string, init?: RequestInit) => Promise<Response>>(),
	bootCapabilities: vi.fn<() => Promise<unknown>>(),
	refreshCapabilities: vi.fn<() => Promise<unknown>>(),
	getPasskey: vi.fn<(options: unknown, init?: unknown) => Promise<unknown>>(async () => ({ id: 'cred' }))
}));

vi.mock('$app/environment', () => ({ browser: true }));
vi.mock('./api', () => ({ apiFetch }));
vi.mock('./workspaceSupport', () => ({ bootCapabilities, refreshCapabilities }));
vi.mock('@dorsk/kagi', () => ({ getPasskey, passkeysSupported: () => true }));

const { auth } = await import('./auth.svelte');

const core = { workspace: true, features: [], switchable: ['organising'] };
const ok = () => Response.json({});
const refused = () => new Response('', { status: 401 });

function holdRefresh() {
	const seen: boolean[] = [];
	let settle!: () => void;
	refreshCapabilities.mockImplementation(() => {
		seen.push(auth.isAuthed);
		return new Promise((resolve) => (settle = () => resolve(core)));
	});
	return { seen, settle: () => settle() };
}

beforeEach(() => {
	localStorage.clear();
	apiFetch.mockReset().mockImplementation(async () => Response.json({ user_id: 'u1' }));
	bootCapabilities.mockReset().mockResolvedValue(null);
	refreshCapabilities.mockReset().mockResolvedValue(core);
	auth.isAuthed = false;
	auth.checking = true;
	auth.cfAccessOnly = false;
	auth.cfAccessError = null;
});

describe('token sign-in', () => {
	it('reads the capabilities before the session counts as signed in', async () => {
		apiFetch.mockResolvedValueOnce(ok());
		const held = holdRefresh();
		const login = auth.login('tok');
		await vi.waitFor(() => expect(refreshCapabilities).toHaveBeenCalledOnce());
		expect(held.seen).toEqual([false]);
		expect(auth.isAuthed).toBe(false);
		held.settle();
		expect(await login).toBe(true);
		expect(auth.isAuthed).toBe(true);
	});

	it('does not probe on a refused token', async () => {
		apiFetch.mockResolvedValueOnce(refused());
		expect(await auth.login('bad')).toBe(false);
		expect(refreshCapabilities).not.toHaveBeenCalled();
		expect(auth.isAuthed).toBe(false);
	});

	it('knows an admin token that left the configuration from a wrong one', async () => {
		const dropped = () => Response.json({ code: 'admin_token_dropped' }, { status: 401 });
		for (const [answer, known] of [[dropped, true], [refused, false]] as const) {
			apiFetch.mockResolvedValueOnce(answer());
			expect(await auth.login('old')).toBe(false);
			expect(auth.adminTokenDropped).toBe(known);
		}
	});

	it('reads them again after signing out and back in', async () => {
		apiFetch.mockImplementation(async () => ok());
		await auth.login('first');
		await auth.logout();
		expect(auth.isAuthed).toBe(false);
		await auth.login('second');
		expect(refreshCapabilities).toHaveBeenCalledTimes(2);
		expect(auth.isAuthed).toBe(true);
	});
});

describe('passkey sign-in', () => {
	const challenge = () => Response.json({ ceremony: 'c1', options: { publicKey: {} } });

	it('answers the ceremony it was given with the modal prompt', async () => {
		apiFetch.mockResolvedValueOnce(challenge()).mockResolvedValueOnce(ok());
		const signal = new AbortController().signal;
		expect(await auth.loginWithPasskey(signal)).toBe(true);
		expect(getPasskey).toHaveBeenLastCalledWith({ publicKey: {} }, { signal });
		const finish = apiFetch.mock.calls[1];
		expect(JSON.parse(String(finish[1]?.body))).toEqual({ ceremony: 'c1', credential: { id: 'cred' } });
	});

	it('stops quietly when the request gave way', async () => {
		apiFetch.mockResolvedValueOnce(challenge());
		getPasskey.mockResolvedValueOnce(null);
		expect(await auth.loginWithPasskey()).toBe(false);
		expect(apiFetch).toHaveBeenCalledOnce();
		expect(auth.isAuthed).toBe(false);
	});

	it('finishes an autofill pick on the ceremony it was started for', async () => {
		apiFetch.mockResolvedValueOnce(ok());
		const credential = { id: 'picked' } as never;
		expect(await auth.finishPasskey({ ceremony: 'c9', options: { publicKey: {} } as never }, credential)).toBe(true);
		expect(JSON.parse(String(apiFetch.mock.calls[0][1]?.body))).toEqual({ ceremony: 'c9', credential: { id: 'picked' } });
		expect(auth.isAuthed).toBe(true);
	});

	it('reads the capabilities before the session counts as signed in', async () => {
		apiFetch.mockResolvedValueOnce(challenge()).mockResolvedValueOnce(ok());
		const held = holdRefresh();
		const login = auth.loginWithPasskey();
		await vi.waitFor(() => expect(refreshCapabilities).toHaveBeenCalledOnce());
		expect(held.seen).toEqual([false]);
		held.settle();
		expect(await login).toBe(true);
		expect(auth.isAuthed).toBe(true);
	});

	it('opens the prompt before awaiting anything, with the timeout the caller set', async () => {
		apiFetch.mockResolvedValueOnce(ok());
		const answered = auth.answerPasskeyChallenge(
			{ ceremony: 'c1', options: { publicKey: { timeout: 300_000 } } as never },
			{ timeout: 60_000 }
		);
		expect(getPasskey).toHaveBeenLastCalledWith({ publicKey: { timeout: 60_000 } }, { signal: undefined });
		expect(await answered).toBe(true);
	});

	it('does not probe when the server refuses the assertion', async () => {
		apiFetch.mockResolvedValueOnce(challenge()).mockResolvedValueOnce(refused());
		expect(await auth.loginWithPasskey()).toBe(false);
		expect(refreshCapabilities).not.toHaveBeenCalled();
	});
});

describe('startup with a cookie session', () => {
	it('retries a boot probe that failed once the session is known good', async () => {
		apiFetch.mockResolvedValueOnce(ok());
		const held = holdRefresh();
		const init = auth.init();
		await vi.waitFor(() => expect(refreshCapabilities).toHaveBeenCalledOnce());
		expect(held.seen).toEqual([false]);
		expect(auth.checking).toBe(true);
		held.settle();
		await init;
		expect(auth.isAuthed).toBe(true);
		expect(auth.checking).toBe(false);
	});

	it('keeps the boot answer when it already came through', async () => {
		bootCapabilities.mockResolvedValue(core);
		apiFetch.mockResolvedValueOnce(ok());
		await auth.init();
		expect(refreshCapabilities).not.toHaveBeenCalled();
		expect(auth.isAuthed).toBe(true);
	});

	it('does not probe without a session', async () => {
		apiFetch.mockResolvedValueOnce(refused());
		await auth.init();
		expect(refreshCapabilities).not.toHaveBeenCalled();
		expect(auth.isAuthed).toBe(false);
	});
});

describe('Cloudflare Access sign-in', () => {
	it('exchanges the assertion before showing a login screen', async () => {
		apiFetch.mockResolvedValueOnce(refused())
			.mockResolvedValueOnce(Response.json({ only: true }))
			.mockResolvedValueOnce(new Response(null, { status: 204 }));
		const held = holdRefresh();
		const init = auth.init();
		await vi.waitFor(() => expect(refreshCapabilities).toHaveBeenCalledOnce());
		expect(auth.checking).toBe(true);
		expect(auth.isAuthed).toBe(false);
		expect(apiFetch.mock.calls[2][0]).toMatch(/\/auth\/cf-access$/);
		expect(apiFetch.mock.calls[2][1]).toEqual({ method: 'POST' });
		held.settle();
		await init;
		expect(auth.isAuthed).toBe(true);
		expect(auth.checking).toBe(false);
	});

	it.each([true, false])('offers retry for an unlinked email (hide token: %s)', async (only) => {
		apiFetch.mockResolvedValueOnce(refused())
			.mockResolvedValueOnce(Response.json({ only }))
			.mockResolvedValueOnce(new Response(null, { status: 403 }));
		await auth.init();
		expect(auth.cfAccessError).toBe('unlinked');
		expect(auth.cfAccessOnly).toBe(only);
		expect(auth.isAuthed).toBe(false);
		expect(auth.checking).toBe(false);

		apiFetch.mockResolvedValueOnce(refused())
			.mockResolvedValueOnce(Response.json({ only }))
			.mockResolvedValueOnce(new Response(null, { status: 204 }));
		await auth.init();
		expect(auth.isAuthed).toBe(true);
		expect(auth.cfAccessError).toBeNull();
	});

	it('keeps existing login options when the Access endpoint is disabled or absent', async () => {
		apiFetch.mockResolvedValueOnce(refused())
			.mockResolvedValueOnce(new Response(null, { status: 404 }));
		await auth.init();
		expect(auth.cfAccessOnly).toBe(false);
		expect(auth.cfAccessError).toBeNull();
		expect(auth.isAuthed).toBe(false);
		expect(apiFetch).toHaveBeenCalledTimes(2);
	});

	it.each([
		['refused', () => refused()],
		['an outage', () => new Response('', { status: 503 })],
		['a network error', () => Promise.reject(new TypeError('Failed to fetch'))],
		['no flag', () => Response.json({})],
		['not json', () => new Response('<html>', { status: 200 })]
	])('keeps the token form when discovery answers %s', async (_, answer) => {
		apiFetch.mockResolvedValueOnce(refused()).mockImplementationOnce(answer as () => Promise<Response>);
		await auth.init();
		expect(auth.cfAccessOnly).toBe(false);
		expect(auth.cfAccessError).toBeNull();
		expect(auth.isAuthed).toBe(false);
		expect(auth.checking).toBe(false);
		expect(apiFetch).toHaveBeenCalledTimes(2);
	});
});
