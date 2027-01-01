import { onDestroy, untrack } from 'svelte';
import type { SessionListItem } from '@bindings/SessionListItem';
import { ApiError } from '#lib/api.ts';
import { m } from '#lib/paraglide/messages.js';
import { endpoints } from '#lib/queries/index.ts';
import { sessionLabel } from '#lib/sessionLabel.ts';
import { settings } from '#lib/settings.svelte.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { onArchivedHere } from './archivedHere.ts';
import { liveSession } from './liveSession.svelte.ts';
import { sessionVoices } from './sessionVoices.svelte.ts';

const pause = (ms: number) => new Promise((done) => setTimeout(done, ms));

/** Keeps live voice and its bubbles in step with their sessions: the name voice
 *  shows, and its end once a session is archived or deleted. `list` is the open
 *  sessions; one missing from it may only be hidden, so the server is asked. Call
 *  during component init. A follow-up that takes the session's place is no end:
 *  the bubble goes on with it, and the server moves the conversation there, a
 *  moment after the archiving. */
export function followLiveSession(list: () => SessionListItem[] | undefined) {
	const open = $derived(list()?.filter((s) => s.status !== 'archived'));
	const listed = $derived(open?.find((s) => s.id === liveSession.sessionId));

	$effect(() => {
		if (!listed) return;
		const name = sessionLabel(listed);
		untrack(() => liveSession.rename(name));
	});

	$effect(() => {
		liveSession.open = open ?? [];
		sessionVoices.open = liveSession.open;
	});

	let over = false;
	const followed = new Set<string>();
	const inVoice = (id: string) => liveSession.isFor(id) || settings.voice.sessions.some((s) => s.id === id);
	const missing = (id: string) => !over && inVoice(id) && !open?.some((s) => s.id === id);
	$effect(() => {
		if (!open) return;
		const ids = settings.voice.sessions.map((s) => s.id);
		if (liveSession.active && liveSession.sessionId) ids.push(liveSession.sessionId);
		const gone = ids.filter((id) => !open.some((s) => s.id === id));
		untrack(() => {
			for (const id of gone) {
				if (followed.has(id)) continue;
				followed.add(id);
				void follow(id, () => missing(id)).finally(() => {
					followed.delete(id);
					liveSession.shut(id, false);
				});
			}
		});
	});

	const off = onArchivedHere((ids) => {
		for (const id of ids) if (inVoice(id)) close(id);
	});
	onDestroy(() => {
		over = true;
		off();
	});
}

function close(id: string) {
	if (liveSession.isFor(id)) toasts.info(m.voice_live_session_closed({ session: liveSession.sessionName }));
	liveSession.leave(id);
}

const LOOK_AGAIN_MS = [500, 1000, 2000, 4000, 8000, 15_000];

/** Asks what became of a session that left the list, until that is known: the
 *  list can be ahead of the archiving. */
export async function follow(id: string, missing: () => boolean): Promise<void> {
	liveSession.shut(id, true);
	for (let n = 0; missing(); n++) {
		const to = await next(id);
		if (!missing()) return;
		if (to === undefined || to === 'open') {
			liveSession.shut(id, to === undefined);
			await pause(LOOK_AGAIN_MS[Math.min(n, LOOK_AGAIN_MS.length - 1)]);
			continue;
		}
		liveSession.shut(id, true);
		if (to && !liveSession.isFor(id)) return liveSession.renewed(id, to.id);
		if (liveSession.isFor(id)) await movesOn(id);
		else await pause(FOLLOW_UP_WAIT_MS);
		if (!missing()) return;
		const late = to ?? (await next(id));
		if (late === 'open' || late === undefined) continue;
		if (late) {
			if (liveSession.isFor(id)) liveSession.end(true);
			return liveSession.renewed(id, late.id);
		}
		return close(id);
	}
}

/** How long, while connected, the server may take to say who goes on. */
export const FOLLOW_UP_WAIT_MS = 6000;
const LOOK_MS = 500;

/** Whether live voice leaves `id` by itself. Without a connection the server
 *  cannot say, and voice gives up on its own. */
export async function movesOn(id: string): Promise<boolean> {
	for (let connected = 0; connected < FOLLOW_UP_WAIT_MS; ) {
		if (!liveSession.isFor(id)) return true;
		await pause(LOOK_MS);
		if (liveSession.voice.status !== 'reconnecting') connected += LOOK_MS;
	}
	return !liveSession.isFor(id);
}

/** The session that continues an archived one, `null` when none does;
 *  `undefined` when the server could not be asked. */
async function next(id: string): Promise<{ id: string } | 'open' | null | undefined> {
	try {
		for (let at = id, n = 0; n < 50; n++) {
			const s = await endpoints.session(at);
			if (s.status !== 'archived') return at === id ? 'open' : { id: at };
			if (!s.next_session_id) return null;
			at = s.next_session_id;
		}
	} catch (e) {
		if (e instanceof ApiError && e.status === 404) return null;
	}
	return undefined;
}
