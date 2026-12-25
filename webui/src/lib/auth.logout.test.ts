// @vitest-environment happy-dom
import { QueryClient } from '@tanstack/svelte-query';
import { createAsyncStoragePersister } from '@tanstack/query-async-storage-persister';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const { apiFetch, waitUntilUp, toastError, dropSubscription } = vi.hoisted(() => ({
	apiFetch: vi.fn<(url: string, init?: RequestInit) => Promise<Response>>(),
	waitUntilUp: vi.fn<() => Promise<void>>(),
	toastError: vi.fn(),
	dropSubscription: vi.fn<() => Promise<void>>()
}));

vi.mock('$app/environment', () => ({ browser: true }));
vi.mock('./api', () => ({ apiFetch }));
vi.mock('./push', () => ({ dropSubscription }));
vi.mock('./workspaceSupport', () => ({
	bootCapabilities: vi.fn(async () => null),
	refreshCapabilities: vi.fn(async () => null)
}));
vi.mock('@dorsk/kagi', () => ({ getPasskey: vi.fn(), passkeysSupported: () => true }));
vi.mock('./toast.svelte', () => ({ toasts: { error: toastError } }));
vi.mock('./backendHealth.svelte', async (importOriginal) => ({
	...(await importOriginal<typeof import('./backendHealth.svelte')>()),
	backendHealth: { waitUntilUp }
}));

const { auth } = await import('./auth.svelte');
const { purgeQueryCache } = await import('./queries/persist');
const { retryDelay } = await import('./backendHealth.svelte');

const CACHE_KEY = 'cctui-query-cache';
const ok = () => new Response(null, { status: 204 });
const failed = () => new Response('', { status: 500 });
const offline = () => Promise.reject(new TypeError('Failed to fetch'));
const logoutPosts = () => apiFetch.mock.calls.filter(([url]) => url.endsWith('/auth/logout')).length;

function cacheOnDisk() {
	const disk = new Map<string, string>([[CACHE_KEY, '{"clientState":{"queries":[{"queryKey":["sessions"]}]}}']]);
	const persister = createAsyncStoragePersister({
		storage: {
			getItem: async (k: string) => disk.get(k) ?? null,
			setItem: async (k: string, v: string) => void disk.set(k, v),
			removeItem: async (k: string) => void disk.delete(k)
		},
		key: CACHE_KEY
	});
	const client = new QueryClient();
	client.setQueryData(['sessions', false], { sessions: [{ id: 'a-session' }] });
	client.setQueryData(['conversation', 'a-session'], { messages: ['secret'] });
	const off = auth.onSignOut(() => void purgeQueryCache(client, persister));
	return { disk, client, off };
}

let unhook = () => {};

beforeEach(() => {
	localStorage.clear();
	apiFetch.mockReset();
	waitUntilUp.mockReset().mockResolvedValue(undefined);
	toastError.mockReset();
	dropSubscription.mockReset().mockResolvedValue(undefined);
	auth.isAuthed = true;
});

afterEach(() => {
	unhook();
	unhook = () => {};
	vi.useRealTimers();
});

describe('sign-out purges the query cache', () => {
	it('logout empties the query cache and removes the persisted client', async () => {
		apiFetch.mockImplementation(async () => ok());
		const { disk, client, off } = cacheOnDisk();
		unhook = off;

		auth.logout();

		expect(auth.isAuthed).toBe(false);
		expect(client.getQueryCache().getAll()).toEqual([]);
		await vi.waitFor(() => expect(disk.has(CACHE_KEY)).toBe(false));
	});

	it('markLoggedOut empties the query cache and removes the persisted client', async () => {
		const { disk, client, off } = cacheOnDisk();
		unhook = off;

		auth.markLoggedOut();

		expect(client.getQueryData(['conversation', 'a-session'])).toBeUndefined();
		expect(client.getQueryCache().getAll()).toEqual([]);
		await vi.waitFor(() => expect(disk.has(CACHE_KEY)).toBe(false));
	});
});

describe('push notices after a sign-out', () => {
	it('logout drops the subscription of this browser', async () => {
		apiFetch.mockImplementation(async () => ok());
		auth.logout();
		expect(dropSubscription).toHaveBeenCalledOnce();
		await vi.waitFor(() => expect(localStorage.getItem('cctui_logout_pending')).toBeNull());
	});

	it('a session that ran out keeps it', () => {
		apiFetch.mockImplementation(async () => new Response('', { status: 401 }));
		auth.markLoggedOut();
		expect(dropSubscription).not.toHaveBeenCalled();
	});
});

describe('text of a form that the sign-out closes', () => {
	it('does not stay in the browser', async () => {
		apiFetch.mockImplementation(offline);
		waitUntilUp.mockImplementation(() => new Promise(() => {}));
		unhook = auth.onSignOut(() => queueMicrotask(() => localStorage.setItem('cctui_spawn_draft', 'the last words')));

		auth.logout();

		await new Promise((r) => setTimeout(r));
		expect(Object.keys(localStorage).filter((k) => k.startsWith('cctui'))).toEqual(['cctui_logout_pending']);
	});
});

describe('unconfirmed logout', () => {
	it('hides the UI at once, warns on a network error and retries when the backend recovers', async () => {
		let recover!: () => void;
		waitUntilUp.mockImplementation(() => new Promise((resolve) => (recover = resolve)));
		apiFetch.mockImplementationOnce(offline).mockImplementation(async () => ok());

		auth.logout();

		expect(auth.isAuthed).toBe(false);
		await vi.waitFor(() => expect(toastError).toHaveBeenCalledOnce());
		expect(logoutPosts()).toBe(1);
		expect(localStorage.getItem('cctui_logout_pending')).toBe('1');

		recover();

		await vi.waitFor(() => expect(logoutPosts()).toBe(2));
		await vi.waitFor(() => expect(localStorage.getItem('cctui_logout_pending')).toBeNull());
		expect(toastError).toHaveBeenCalledOnce();
	});

	it('warns on a 500 and retries until the server confirms', async () => {
		vi.useFakeTimers();
		apiFetch
			.mockImplementationOnce(async () => failed())
			.mockImplementationOnce(async () => failed())
			.mockImplementation(async () => ok());

		auth.logout();
		await vi.advanceTimersByTimeAsync(0);

		expect(auth.isAuthed).toBe(false);
		expect(toastError).toHaveBeenCalledOnce();
		expect(logoutPosts()).toBe(1);

		await vi.advanceTimersByTimeAsync(retryDelay(0));
		expect(logoutPosts()).toBe(2);
		await vi.advanceTimersByTimeAsync(retryDelay(1));
		expect(logoutPosts()).toBe(3);
		expect(localStorage.getItem('cctui_logout_pending')).toBeNull();
		expect(toastError).toHaveBeenCalledOnce();
		expect(waitUntilUp).not.toHaveBeenCalled();
	});

	it('does not warn when the server confirms', async () => {
		apiFetch.mockImplementation(async () => ok());
		auth.logout();
		await vi.waitFor(() => expect(localStorage.getItem('cctui_logout_pending')).toBeNull());
		expect(toastError).not.toHaveBeenCalled();
	});

	it('a reload while unconfirmed stays signed out and retries before probing the session', async () => {
		localStorage.setItem('cctui_logout_pending', '1');
		apiFetch.mockImplementation(async () => ok());

		await auth.init();

		expect(auth.isAuthed).toBe(false);
		expect(auth.checking).toBe(false);
		await vi.waitFor(() => expect(logoutPosts()).toBe(1));
		expect(apiFetch.mock.calls.some(([url]) => url.endsWith('/me'))).toBe(false);
	});

	it('a sign-in ends the retries so the new session cookie is not cleared', async () => {
		vi.useFakeTimers();
		apiFetch.mockImplementation(async (url) => (url.endsWith('/auth/logout') ? failed() : ok()));

		auth.logout();
		await vi.advanceTimersByTimeAsync(0);
		expect(logoutPosts()).toBe(1);

		expect(await auth.login('next-user')).toBe(true);
		await vi.advanceTimersByTimeAsync(60_000);

		expect(logoutPosts()).toBe(1);
		expect(localStorage.getItem('cctui_logout_pending')).toBeNull();
	});
});

describe('startup session check', () => {
	it('a 401 at startup purges the query cache, its persisted copy and cctui storage', async () => {
		apiFetch.mockImplementation(async () => new Response('', { status: 401 }));
		localStorage.setItem('cctui_draft_a-session', 'previous account draft');
		auth.isAuthed = false;
		const { disk, client, off } = cacheOnDisk();
		unhook = off;

		await auth.init();

		expect(auth.isAuthed).toBe(false);
		expect(auth.checking).toBe(false);
		expect(client.getQueryCache().getAll()).toEqual([]);
		expect(localStorage.getItem('cctui_draft_a-session')).toBeNull();
		await vi.waitFor(() => expect(disk.has(CACHE_KEY)).toBe(false));
	});

	it('keeps the cache when the startup check confirms the session', async () => {
		apiFetch.mockImplementation(async () => Response.json({}));
		auth.isAuthed = false;
		const { disk, client, off } = cacheOnDisk();
		unhook = off;

		await auth.init();

		expect(auth.isAuthed).toBe(true);
		expect(client.getQueryData(['conversation', 'a-session'])).toEqual({ messages: ['secret'] });
		expect(disk.has(CACHE_KEY)).toBe(true);
	});
});

describe('messages and drafts at the end of a sign-in', () => {
	const DRAFT = 'cctui_draft_a-session';
	const MESSAGE = 'cctui_unsent_a-session';
	const kept = () => [DRAFT, MESSAGE].filter((k) => localStorage.getItem(k) !== null);
	const signsIn = (user_id: string | null) =>
		apiFetch.mockImplementation(async (url) => (url.endsWith('/me') ? Response.json({ user_id }) : ok()));
	const write = () => {
		for (const k of [DRAFT, MESSAGE]) localStorage.setItem(k, 'words of ann');
	};
	const forgotten = vi.fn();

	beforeEach(async () => {
		forgotten.mockReset();
		unhook = auth.onForget(forgotten);
		signsIn('ann');
		await auth.login('ann');
		write();
		forgotten.mockReset();
	});

	/** The server says 401, and no other way in is offered. */
	const runsOut = async () => {
		apiFetch.mockImplementation(async () => new Response('', { status: 401 }));
		auth.markLoggedOut();
		await vi.waitFor(() => expect(auth.checking).toBe(false));
		expect(auth.isAuthed).toBe(false);
	};

	it('are forgotten when the person signs out', () => {
		auth.logout();
		expect(kept()).toEqual([]);
		expect(forgotten).toHaveBeenCalled();
	});

	it('wait when the sign-in ran out, and go on for the same person', async () => {
		await runsOut();
		expect(kept()).toEqual([DRAFT, MESSAGE]);
		signsIn('ann');
		await auth.login('ann');
		expect(kept()).toEqual([DRAFT, MESSAGE]);
		expect(forgotten).not.toHaveBeenCalled();
	});

	it('are forgotten before another person counts as signed in', async () => {
		await runsOut();
		signsIn('bob');
		const seen: unknown[] = [];
		unhook();
		unhook = auth.onForget(() => seen.push([auth.isAuthed, kept()]));
		await auth.login('bob');
		expect(seen).toEqual([[false, []]]);
		expect(auth.isAuthed).toBe(true);
	});

	it('are forgotten when the server does not say who signed in', async () => {
		await runsOut();
		signsIn(null);
		await auth.login('someone');
		expect(kept()).toEqual([]);
	});

	it('without a name are those of the person who is signed in all along', async () => {
		localStorage.removeItem('cctui_owner');
		await auth.init();
		expect(kept()).toEqual([DRAFT, MESSAGE]);
		expect(localStorage.getItem('cctui_owner')).toBe('ann');
	});

	it('without a name are forgotten when nobody is signed in', async () => {
		localStorage.removeItem('cctui_owner');
		await runsOut();
		expect(kept()).toEqual([]);
	});

	it('of this page go when another tab signs somebody else in', async () => {
		signsIn('bob');
		localStorage.setItem('cctui_owner', 'bob');
		window.dispatchEvent(new StorageEvent('storage', { key: 'cctui_owner' }));
		expect(auth.isAuthed).toBe(false);
		expect(forgotten).toHaveBeenCalledOnce();
		await vi.waitFor(() => expect(auth.isAuthed).toBe(true));
	});
});
