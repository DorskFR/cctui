import { browser } from '$app/env';
import { api } from './api';
import type { Draft } from '@bindings/Draft';
import type { DraftList } from '@bindings/DraftList';
import type { PutDraftRequest } from '@bindings/PutDraftRequest';
import { draftAdded, type DraftRemote, drafts, hydrateLocal, localRoamingKeys, setDraftRemote } from './drafts';
import { redactStoredText } from './redactTag';
import { hasFeature } from './features.svelte';
import { backendHealth } from './backendHealth.svelte';

/** Set once this browser's pre-existing drafts have been pushed up, so a later
 *  visit does not resurrect a draft the user deleted on another device. */
const IMPORTED = 'cctui_drafts_imported';

/** When each text was sent that the server has not confirmed yet, by key. Kept
 *  over a reload: the text itself is in this browser either way. */
const UNSAVED = 'cctui_unsaved_drafts';

const SAVE_DEBOUNCE_MS = 700;

function unsavedTimes(): Record<string, number> {
	try {
		const raw: unknown = JSON.parse(drafts.get(UNSAVED) || '{}');
		return raw && typeof raw === 'object' ? (raw as Record<string, number>) : {};
	} catch {
		return {};
	}
}

function noteUnsaved(key: string, sentAt: number | null) {
	const times = unsavedTimes();
	if (sentAt === null && !(key in times)) return;
	if (sentAt === null) delete times[key];
	else times[key] = sentAt;
	hydrateLocal(UNSAVED, Object.keys(times).length ? JSON.stringify(times) : '');
}

/** A draft key travels as one path segment; percent-encoding keeps the unit
 *  separators and working-directory slashes inside spawn-slot keys intact. */
function draftPath(key: string): string {
	return `/drafts/${encodeURIComponent(key)}`;
}

class ServerDrafts implements DraftRemote {
	#timers = new Map<string, ReturnType<typeof setTimeout>>();
	#pending = new Map<string, string>();
	/** Keys whose last write the server has not confirmed. */
	#unsaved = new Map<string, symbol>();
	#loading: Promise<void> | null = null;
	/** Bumped on sign-out, so an answer for the previous account is dropped. */
	#generation = 0;
	#suspended = false;

	/** Push a roaming key, debounced per key so a keystroke is not a request. */
	put(key: string, text: string) {
		if (!browser || !hasFeature('drafts')) return;
		if (this.#suspended) return noteUnsaved(key, Date.now());
		this.#pending.set(key, text);
		const existing = this.#timers.get(key);
		if (existing) clearTimeout(existing);
		this.#timers.set(
			key,
			setTimeout(() => this.#send(key), SAVE_DEBOUNCE_MS)
		);
	}

	del(key: string) {
		if (!browser || !hasFeature('drafts')) return;
		if (this.#suspended) return noteUnsaved(key, Date.now());
		this.#cancel(key);
		// Offline / already gone: the local mirror is already cleared.
		this.#write(key, api.del(draftPath(key)));
	}

	#write(key: string, request: Promise<unknown>, sentAt = Date.now()) {
		const write = Symbol();
		this.#unsaved.set(key, write);
		noteUnsaved(key, sentAt);
		request.then(
			() => {
				if (this.#unsaved.get(key) !== write) return;
				this.#unsaved.delete(key);
				noteUnsaved(key, null);
			},
			() => {}
		);
	}

	/** Adopts what the server has added below this browser's text since. Text
	 *  still on its way there makes its copy stale: that is left alone. */
	async refresh(key: string): Promise<void> {
		if (!browser || !hasFeature('drafts')) return;
		const generation = this.#generation;
		const stale = () => generation !== this.#generation || this.#pending.has(key) || this.#unsaved.has(key);
		if (stale()) return;
		const before = drafts.get(key);
		const theirs = await api.get<Partial<Draft> | null>(draftPath(key)).then(
			(d) => d?.text,
			() => undefined
		);
		if (typeof theirs !== 'string') return;
		const known = redactStoredText(before);
		if (stale() || drafts.get(key) !== before || theirs === known || !theirs.startsWith(known)) return;
		hydrateLocal(key, before + theirs.slice(known.length));
		draftAdded(key);
	}

	#cancel(key: string) {
		const t = this.#timers.get(key);
		if (t) clearTimeout(t);
		this.#timers.delete(key);
		this.#pending.delete(key);
	}

	/** Sends again what did not reach the server, unless a newer text is queued. */
	retry() {
		if (!browser || this.#suspended || !hasFeature('drafts')) return;
		for (const [key, sentAt] of Object.entries(unsavedTimes())) {
			if (this.#pending.has(key)) continue;
			const text = redactStoredText(drafts.get(key));
			this.#write(key, text ? api.put(draftPath(key), { text }) : api.del(draftPath(key)), sentAt);
		}
	}

	#send(key: string, keepalive = false) {
		const text = this.#pending.get(key);
		this.#timers.delete(key);
		this.#pending.delete(key);
		if (text === undefined) return;
		const body: PutDraftRequest = { text: redactStoredText(text) };
		// Offline / 401: the local mirror still holds the text.
		this.#write(key, api.put(draftPath(key), body, keepalive ? { keepalive: true } : undefined));
	}

	/** Send every queued write immediately; without this a reload inside the
	 *  debounce window loses the draft the server never heard about. */
	flush() {
		for (const [key, timer] of [...this.#timers]) {
			clearTimeout(timer);
			this.#send(key, true);
		}
	}

	suspend() {
		for (const key of this.#pending.keys()) noteUnsaved(key, Date.now());
		this.reset();
		this.#suspended = true;
	}

	reset() {
		for (const t of this.#timers.values()) clearTimeout(t);
		this.#timers.clear();
		this.#pending.clear();
		this.#unsaved.clear();
		this.#loading = null;
		this.#generation++;
	}

	/** Adopt the server's drafts into the local mirror, then push up whatever
	 *  this browser had first. Safe to call repeatedly; runs once per sign-in. */
	load(): Promise<void> {
		if (!browser || !hasFeature('drafts')) return Promise.resolve();
		setDraftRemote(this);
		this.#suspended = false;
		this.#loading ??= this.#pull();
		return this.#loading;
	}

	get ready(): Promise<void> {
		return this.#loading ?? Promise.resolve();
	}

	async #pull(): Promise<void> {
		// Snapshot before hydrating: afterwards a server key is indistinguishable
		// from one this browser already had.
		const local = localRoamingKeys();
		const generation = this.#generation;
		let list: DraftList;
		try {
			list = await api.get<DraftList>('/drafts');
		} catch {
			if (generation === this.#generation) this.#loading = null;
			return;
		}
		if (generation !== this.#generation) return;
		const onServer = new Set<string>();
		const unsaved = unsavedTimes();
		for (const d of list.drafts) {
			onServer.add(d.key);
			if (unsaved[d.key] > Date.parse(d.updated_at)) continue;
			noteUnsaved(d.key, null);
			// Adopting the server's text makes a write queued before the load stale:
			// letting it fire would push this tab's older copy back over it.
			this.#cancel(d.key);
			// The server only ever holds the masked form: keep this browser's real
			// value when it is what the server copy was masked from.
			const mine = drafts.get(d.key);
			if (mine && redactStoredText(mine) === d.text) continue;
			hydrateLocal(d.key, d.text);
		}
		this.retry();
		if (localStorage.getItem(IMPORTED)) return;
		for (const key of local) {
			if (onServer.has(key) || key in unsaved) continue;
			const text = drafts.get(key);
			if (!text) continue;
			this.#pending.set(key, text);
			this.#send(key);
		}
		hydrateLocal(IMPORTED, '1');
	}
}

export const serverDrafts = new ServerDrafts();

if (browser) {
	setDraftRemote(serverDrafts);
	backendHealth.onRecover(() => serverDrafts.retry());
	const flush = () => serverDrafts.flush();
	window.addEventListener('pagehide', flush);
	document.addEventListener('visibilitychange', () => {
		if (document.visibilityState === 'hidden') flush();
	});
}
