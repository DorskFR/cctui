import { tick } from 'svelte';
import { browser } from '$app/env';
import { apiFetch } from './api';
import { backendHealth, isNetworkError, isOutageStatus, retryDelay } from './backendHealth.svelte';
import { apiBase } from './config';
import { clearCctuiStorage, detachDrafts, suspendDrafts } from './drafts';
import { hasFeature } from './features.svelte';
import {
	getPasskey,
	passkeysSupported,
	type AuthenticationResponseJSON,
	type RequestOptionsJSON
} from '@dorsk/kagi';
import { OWNER_KEY, owner } from './owner';
import { dropSubscription } from './push';
import { bootCapabilities, refreshCapabilities } from './workspaceSupport';
import { toasts } from './toast.svelte';
import { m } from './paraglide/messages.js';
import type { MeResponse } from '@bindings/MeResponse';
import type { PasskeyAssertion } from '@bindings/PasskeyAssertion';
import type { PasskeyChallenge } from '@bindings/PasskeyChallenge';
import type { PasskeyConfig } from '@bindings/PasskeyConfig';

/** Survives the storage wipe and a reload: until the server confirms the
 *  sign-out, its cookie would sign the previous user back in. */
const LOGOUT_PENDING = 'cctui_logout_pending';

function logoutPending(): boolean {
	try {
		return localStorage.getItem(LOGOUT_PENDING) !== null;
	} catch {
		return false;
	}
}

function setLogoutPending(on: boolean) {
	try {
		if (on) localStorage.setItem(LOGOUT_PENDING, '1');
		else localStorage.removeItem(LOGOUT_PENDING);
	} catch {
		/* blocked storage: the in-tab retry still runs */
	}
}

export type PasskeyAnswerOptions = {
	signal?: AbortSignal;
	timeout?: number;
};

type AccessError = 'unlinked' | 'refused' | 'unavailable';

/** A request that hangs never fails by itself, and the start waits for this one. */
const ME_LIMIT_MS = 10_000;

async function personOf(res: Response): Promise<string | null> {
	const me = (await res.json().catch(() => null)) as MeResponse | null;
	return me?.user_id ?? null;
}

/**
 * Auth state backed by an `HttpOnly` cookie. The token is set
 * server-side by `POST /api/v1/auth/login` and sent automatically by the browser
 * on same-origin requests and the WS upgrade — it is never readable from JS and
 * never stored in `localStorage` or a URL. We therefore can't inspect the token
 * here; we only track whether the session is authenticated, learned by probing
 * `GET /api/v1/me`.
 */
class Auth {
	cfAccessOnly = $state(false);
	/** The last token tried was an admin token that left `CCTUI_ADMIN_TOKENS`. */
	adminTokenDropped = $state(false);
	cfAccessError = $state<AccessError | null>(null);
	/** Whether the cookie session is currently valid. */
	isAuthed = $state<boolean>(false);
	/** True until the initial probe resolves, so the UI need not flash the login
	 *  screen before we know the cookie's state. */
	checking = $state<boolean>(true);

	/** Probe the cookie session on startup. The capabilities need a login, so
	 *  every way of becoming signed in reads them before `isAuthed` flips: the
	 *  shell and its feature-gated fetches only start once the list is known. */
	async init(): Promise<void> {
		if (!browser) return;
		this.checking = true;
		if (logoutPending()) {
			this.isAuthed = false;
			this.checking = false;
			void this.#confirmLogout();
			return;
		}
		for (;;) {
			try {
				const res = await apiFetch(`${apiBase()}/me`, { signal: AbortSignal.timeout(ME_LIMIT_MS) });
				if (!isOutageStatus(res.status)) {
					if (res.ok) this.#admit(await personOf(res), true);
					if (res.ok && !await bootCapabilities()) await refreshCapabilities();
					if (res.ok) this.isAuthed = true;
					else {
						this.#expire();
						await this.#tryCloudflareAccess();
					}
					break;
				}
			} catch (e) {
				if (!isNetworkError(e) && (e as Error)?.name !== 'TimeoutError') {
					this.isAuthed = false;
					break;
				}
			}
			await backendHealth.waitUntilUp();
		}
		this.checking = false;
	}

	/** Discover Access before rendering the form, and exchange its assertion
	 *  using the same origin that received the application cookie. */
	async #tryCloudflareAccess(): Promise<void> {
		this.cfAccessError = null;
		// Servers without Access answer 401 or 404 here: only `only: true` hides the form.
		this.cfAccessOnly = false;
		let only: unknown;
		try {
			const cfg = await apiFetch(`${apiBase()}/auth/cf-access`, { cache: 'no-store' });
			if (!cfg.ok) return;
			({ only } = await cfg.json());
		} catch {
			return;
		}
		if (typeof only !== 'boolean') return;
		this.cfAccessOnly = only;
		try {
			const res = await apiFetch(`${apiBase()}/auth/cf-access`, { method: 'POST' });
			if (res.status === 204) {
				await this.#signedIn();
				await refreshCapabilities();
				this.isAuthed = true;
			} else {
				this.cfAccessError = res.status === 403 ? 'unlinked' :
					isOutageStatus(res.status) ? 'unavailable' : 'refused';
			}
		} catch {
			this.cfAccessError = 'unavailable';
		}
	}

	/** Exchange a token for the `HttpOnly` cookie. Returns true on success. */
	async login(token: string): Promise<boolean> {
		const res = await apiFetch(`${apiBase()}/auth/login`, {
			method: 'POST',
			headers: { 'Content-Type': 'application/json' },
			body: JSON.stringify({ token })
		});
		if (res.ok) {
			await this.#signedIn();
			await refreshCapabilities();
		}
		this.adminTokenDropped =
			res.status === 401 && (await res.json().catch(() => null))?.code === 'admin_token_dropped';
		this.isAuthed = res.ok;
		return res.ok;
	}

	/** What the login screen may offer before anyone has authenticated: whether
	 *  this server can run a passkey ceremony, whether anyone has enrolled one,
	 *  and whether the read should start on its own. Any failure answers "no
	 *  passkeys", so an older server simply shows the token box. */
	async passkeyConfig(): Promise<PasskeyConfig | null> {
		if (!browser || !passkeysSupported() || !hasFeature('passkeys')) return null;
		try {
			const res = await apiFetch(`${apiBase()}/auth/passkey/config`);
			if (!res.ok) return null;
			return await res.json() as PasskeyConfig;
		} catch {
			return null;
		}
	}

	/** Sign in with a passkey. The assertion is the credential: on success the
	 *  server mints a session key and sets the same `HttpOnly` cookie the token
	 *  login sets, so nothing downstream can tell the two apart.
	 *
	 *  Throws the browser's `NotAllowedError` when the user dismisses the
	 *  dialog; returns false when the server refuses. */
	async loginWithPasskey(signal?: AbortSignal): Promise<boolean> {
		const challenge = await this.passkeyChallenge();
		if (!challenge) return false;
		return this.answerPasskeyChallenge(challenge, { signal });
	}

	/** Start a sign-in ceremony. Fetched ahead of a tap so the browser prompt
	 *  opens inside the tap's user activation. */
	async passkeyChallenge(): Promise<PasskeyChallenge | null> {
		const res = await apiFetch(`${apiBase()}/auth/passkey/login/start`, { method: 'POST' });
		if (!res.ok) return null;
		return await res.json() as PasskeyChallenge;
	}

	/** Answer a started ceremony with the modal prompt. With no autofill request
	 *  open the prompt opens synchronously, before the first await; an open one
	 *  is withdrawn first. `timeout` overrides the server's authenticator timeout. */
	async answerPasskeyChallenge(
		challenge: PasskeyChallenge,
		{ signal, timeout }: PasskeyAnswerOptions = {}
	): Promise<boolean> {
		const options = challenge.options as RequestOptionsJSON;
		const publicKey = timeout === undefined ? options.publicKey : { ...options.publicKey, timeout };
		const credential = await getPasskey({ ...options, publicKey }, { signal });
		if (!credential) return false;
		return this.finishPasskey(challenge, credential);
	}

	/** Send the assertion for a started ceremony; true once the session is open. */
	async finishPasskey(challenge: PasskeyChallenge, credential: AuthenticationResponseJSON): Promise<boolean> {
		const finishRes = await apiFetch(`${apiBase()}/auth/passkey/login/finish`, {
			method: 'POST',
			headers: { 'Content-Type': 'application/json' },
			body: JSON.stringify({ ceremony: challenge.ceremony, credential } satisfies PasskeyAssertion)
		});
		if (finishRes.ok) {
			await this.#signedIn();
			await refreshCapabilities();
		}
		this.isAuthed = finishRes.ok;
		return finishRes.ok;
	}

	#signOutHooks = new Set<() => void>();
	#logoutRun = 0;

	/** Run `fn` on every sign-out, whichever way it happens. */
	onSignOut(fn: () => void): () => void {
		this.#signOutHooks.add(fn);
		return () => this.#signOutHooks.delete(fn);
	}

	/** Drop back to the login screen at once; the server's confirmation that
	 *  the cookie is gone is chased in the background. */
	logout(): void {
		this.#signOut();
		setLogoutPending(true);
		void this.#confirmLogout();
	}

	/** Called by the API/WS layer on a 401 so the UI returns to login. */
	markLoggedOut(): void {
		const wasAuthed = this.isAuthed;
		this.#expire();
		if (wasAuthed && !this.checking) void this.init();
	}

	#forgetHooks = new Set<() => void>();

	/** Run `fn` when what this page holds of its person must go: they signed
	 *  out, or somebody else signs in. */
	onForget(fn: () => void): () => void {
		this.#forgetHooks.add(fn);
		return () => this.#forgetHooks.delete(fn);
	}

	#leave() {
		this.isAuthed = false;
		for (const fn of this.#signOutHooks) fn();
	}

	/** The sign-in ran out: messages and drafts stay for the person they belong
	 *  to, if that is known. */
	#expire() {
		if (!owner.stored()) return this.#signOut();
		suspendDrafts();
		this.#leave();
	}

	#signOut() {
		this.#leave();
		this.#forget();
		// A form that is closed by the sign-out saves its files once more.
		void tick().then(() => {
			if (!this.isAuthed && !owner.stored()) this.#clearStorage();
		});
	}

	#forget() {
		this.#clearStorage();
		this.#forgetPage();
	}

	#forgetPage() {
		detachDrafts();
		for (const fn of this.#forgetHooks) fn();
	}

	#clearStorage() {
		const pending = logoutPending();
		clearCctuiStorage();
		if (pending) setLogoutPending(true);
	}

	/** Another tab signed out, or signed somebody else in, for all tabs. */
	#ownerChanged = (e: StorageEvent) => {
		if ((e.key !== null && e.key !== OWNER_KEY) || owner.holds()) return;
		if (!owner.stored()) return this.#signOut();
		this.#leave();
		this.#forgetPage();
		void this.init();
	};

	constructor() {
		if (browser) window.addEventListener('storage', this.#ownerChanged);
	}

	async #signedIn(): Promise<void> {
		this.#logoutRun++;
		setLogoutPending(false);
		this.#admit(await this.#person(), false);
	}

	/** Who the new sign-in is; `null` when the server does not say. */
	async #person(): Promise<string | null> {
		for (;;) {
			try {
				const res = await apiFetch(`${apiBase()}/me`, { signal: AbortSignal.timeout(ME_LIMIT_MS) });
				if (!isOutageStatus(res.status)) return res.ok ? await personOf(res) : null;
			} catch (e) {
				if (!isNetworkError(e) && (e as Error)?.name !== 'TimeoutError') return null;
			}
			await backendHealth.waitUntilUp();
		}
	}

	/** Before anything is read or sent for `id`: what another person left in this
	 *  browser or on this page goes. `resumed`: the sign-in was there all along,
	 *  so what is kept without a name is theirs. */
	#admit(id: string | null, resumed: boolean) {
		if (!id && resumed) return;
		const kept = owner.stored();
		const same = !!id && (kept ? kept === id : resumed);
		if (!same) this.#forget();
		else if (owner.person && owner.person !== id) this.#forgetPage();
		owner.set(id);
	}

	/** POST the logout until the server confirms it, warning once. A sign-in
	 *  meanwhile ends the loop: its cookie must not be cleared. */
	async #confirmLogout(): Promise<void> {
		// Only a wanted sign-out: an expired session must not silence the user's own device.
		void dropSubscription();
		const run = ++this.#logoutRun;
		let warned = false;
		for (let attempt = 0; ; attempt++) {
			let outage = false;
			try {
				const res = await apiFetch(`${apiBase()}/auth/logout`, { method: 'POST' });
				if (run !== this.#logoutRun) return;
				if (res.ok || res.status === 401) {
					setLogoutPending(false);
					if (res.headers.get('x-cctui-cf-access-logout') === '1') {
						location.assign('/cdn-cgi/access/logout');
					}
					return;
				}
				outage = isOutageStatus(res.status);
			} catch {
				if (run !== this.#logoutRun) return;
				outage = true;
			}
			if (!warned) {
				warned = true;
				toasts.error(m.auth_logout_unconfirmed());
			}
			if (outage) await backendHealth.waitUntilUp();
			else await new Promise((resolve) => setTimeout(resolve, retryDelay(attempt)));
			if (run !== this.#logoutRun) return;
		}
	}
}

export const auth = new Auth();
