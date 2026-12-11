import { browser } from '$app/env';
import { apiFetch } from './api';
import { backendHealth, isNetworkError, isOutageStatus } from './backendHealth.svelte';
import { apiBase } from './config';
import { clearCctuiStorage } from './drafts';
import { hasFeature } from './features.svelte';
import {
	getPasskey,
	passkeysSupported,
	type AuthenticationResponseJSON,
	type RequestOptionsJSON
} from '@dorsk/kagi';
import { bootCapabilities, refreshCapabilities } from './workspaceSupport';
import type { PasskeyAssertion } from '@bindings/PasskeyAssertion';
import type { PasskeyChallenge } from '@bindings/PasskeyChallenge';
import type { PasskeyConfig } from '@bindings/PasskeyConfig';

export type PasskeyAnswerOptions = {
	signal?: AbortSignal;
	timeout?: number;
};

/**
 * Auth state backed by an `HttpOnly` cookie. The token is set
 * server-side by `POST /api/v1/auth/login` and sent automatically by the browser
 * on same-origin requests and the WS upgrade — it is never readable from JS and
 * never stored in `localStorage` or a URL. We therefore can't inspect the token
 * here; we only track whether the session is authenticated, learned by probing
 * `GET /api/v1/me`.
 */
class Auth {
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
		for (;;) {
			try {
				const res = await apiFetch(`${apiBase()}/me`);
				if (!isOutageStatus(res.status)) {
					if (res.ok && !await bootCapabilities()) await refreshCapabilities();
					this.isAuthed = res.ok;
					break;
				}
			} catch (e) {
				if (!isNetworkError(e)) {
					this.isAuthed = false;
					break;
				}
			}
			await backendHealth.waitUntilUp();
		}
		this.checking = false;
	}

	/** Exchange a token for the `HttpOnly` cookie. Returns true on success. */
	async login(token: string): Promise<boolean> {
		const res = await apiFetch(`${apiBase()}/auth/login`, {
			method: 'POST',
			headers: { 'Content-Type': 'application/json' },
			body: JSON.stringify({ token })
		});
		if (res.ok) await refreshCapabilities();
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
		if (finishRes.ok) await refreshCapabilities();
		this.isAuthed = finishRes.ok;
		return finishRes.ok;
	}

	/** Clear the cookie server-side and drop back to the login screen. */
	async logout(): Promise<void> {
		try {
			await apiFetch(`${apiBase()}/auth/logout`, { method: 'POST' });
		} catch {
			/* clear locally regardless of network outcome */
		}
		this.isAuthed = false;
		clearCctuiStorage();
	}

	/** Called by the API/WS layer on a 401 so the UI returns to login. */
	markLoggedOut(): void {
		this.isAuthed = false;
		clearCctuiStorage();
	}
}

export const auth = new Auth();
