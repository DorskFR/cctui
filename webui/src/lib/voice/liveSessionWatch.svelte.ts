import { untrack } from 'svelte';
import type { SessionListItem } from '@bindings/SessionListItem';
import { ApiError } from '#lib/api.ts';
import { m } from '#lib/paraglide/messages.js';
import { endpoints } from '#lib/queries/index.ts';
import { sessionLabel } from '#lib/sessionLabel.ts';
import { settings } from '#lib/settings.svelte.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { liveSession } from './liveSession.svelte.ts';
import { sessionVoices } from './sessionVoices.svelte.ts';

/** Keeps live voice in step with its session: the name it shows, and its end
 *  once the session is archived or deleted. `list` is the open sessions; one
 *  missing from it may only be hidden, so the server is asked. Call during
 *  component init. A follow-up that takes the session's place is no end: the
 *  server moves the conversation there, a moment after the archiving. */
export function followLiveSession(list: () => SessionListItem[] | undefined) {
	const listed = $derived.by(() => list()?.find((s) => s.id === liveSession.sessionId));
	const missing = $derived(liveSession.active && list() !== undefined && !listed);

	$effect(() => {
		if (!listed) return;
		const name = sessionLabel(listed);
		untrack(() => liveSession.rename(name));
	});

	$effect(() => {
		liveSession.open = list() ?? [];
		sessionVoices.open = liveSession.open;
	});

	/** Bubbles whose session is gone from the list, and was looked up already. */
	const looked = new Set<string>();
	$effect(() => {
		const open = list();
		if (!open) return;
		const gone = settings.voice.sessions.filter((s) => !open.some((o) => o.id === s.id) && !looked.has(s.id));
		for (const { id } of gone) {
			looked.add(id);
			void next(id).then((to) => {
				if (to === undefined || liveSession.isFor(id)) return;
				if (to) liveSession.renewed(id, to);
				else liveSession.leave(id);
			});
		}
	});

	$effect(() => {
		const id = liveSession.sessionId;
		if (!missing || !id) return;
		void closed(id).then(async (gone) => {
			if (!gone || (await movesOn(id))) return;
			toasts.info(m.voice_live_session_closed({ session: liveSession.sessionName }));
			liveSession.end();
			liveSession.leave(id);
		});
	});
}

/** How long, while connected, the server may take to say who goes on. */
export const FOLLOW_UP_WAIT_MS = 6000;
const LOOK_MS = 500;

/** Whether live voice leaves `id` by itself. Without a connection the server
 *  cannot say, and voice gives up on its own. */
export async function movesOn(id: string): Promise<boolean> {
	for (let connected = 0; connected < FOLLOW_UP_WAIT_MS; ) {
		if (!liveSession.isFor(id)) return true;
		await new Promise((done) => setTimeout(done, LOOK_MS));
		if (liveSession.voice.status !== 'reconnecting') connected += LOOK_MS;
	}
	return !liveSession.isFor(id);
}

/** The session that continues an archived one, `null` when none does;
 *  `undefined` while it is open or unknown. */
async function next(id: string): Promise<string | null | undefined> {
	try {
		for (let at = id, n = 0; n < 50; n++) {
			const s = await endpoints.session(at);
			if (s.status !== 'archived') return at === id ? undefined : at;
			if (!s.next_session_id) return null;
			at = s.next_session_id;
		}
	} catch (e) {
		if (e instanceof ApiError && e.status === 404) return null;
	}
	return undefined;
}

async function closed(id: string): Promise<boolean> {
	try {
		return (await endpoints.session(id)).status === 'archived';
	} catch (e) {
		return e instanceof ApiError && e.status === 404;
	}
}
