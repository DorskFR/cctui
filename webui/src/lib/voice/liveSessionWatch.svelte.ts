import { untrack } from 'svelte';
import type { SessionListItem } from '@bindings/SessionListItem';
import { ApiError } from '#lib/api.ts';
import { m } from '#lib/paraglide/messages.js';
import { endpoints } from '#lib/queries/index.ts';
import { sessionLabel } from '#lib/sessionLabel.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { liveSession } from './liveSession.svelte.ts';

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
		const id = liveSession.sessionId;
		if (!missing || !id) return;
		void closed(id).then(async (gone) => {
			if (!gone || (await movesOn(id))) return;
			toasts.info(m.voice_live_session_closed({ session: liveSession.sessionName }));
			liveSession.end();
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

async function closed(id: string): Promise<boolean> {
	try {
		return (await endpoints.session(id)).status === 'archived';
	} catch (e) {
		return e instanceof ApiError && e.status === 404;
	}
}
