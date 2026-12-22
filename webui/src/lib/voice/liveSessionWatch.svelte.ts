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
 *  component init. */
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
		void closed(id).then((gone) => {
			if (!gone || !liveSession.isFor(id)) return;
			toasts.info(m.voice_live_session_closed({ session: liveSession.sessionName }));
			liveSession.end();
		});
	});
}

async function closed(id: string): Promise<boolean> {
	try {
		return (await endpoints.session(id)).status === 'archived';
	} catch (e) {
		return e instanceof ApiError && e.status === 404;
	}
}
