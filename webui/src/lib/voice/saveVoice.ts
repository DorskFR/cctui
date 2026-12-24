import type { VoiceOverride } from '@bindings/VoiceOverride';
import type { QueryClient } from '@tanstack/svelte-query';
import { errMessage } from '#lib/api.ts';
import { m } from '#lib/paraglide/messages.js';
import { endpoints, qk } from '#lib/queries/index.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { sessionVoices } from './sessionVoices.svelte.ts';

/** Saves on the session what it speaks with; it counts at once. */
export async function saveVoice(qc: QueryClient, id: string, next: VoiceOverride): Promise<void> {
	try {
		await sessionVoices.pick(id, next, async (o) => {
			await endpoints.putSessionVoice(id, o);
			await qc.invalidateQueries({ queryKey: qk.sessionsAll });
		});
	} catch (e) {
		toasts.error(m.voice_menu_failed({ error: errMessage(e) }));
	}
}
