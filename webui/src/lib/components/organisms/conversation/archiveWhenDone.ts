import { api } from '#lib/api.ts';
import type { AutoArchiveRequest } from '@bindings/AutoArchiveRequest';

/** Arm (or cancel) the server's archive once the session's turn ends. */
export const setArchiveWhenDone = (sessionId: string, enabled: boolean) =>
	api.put<void>(`/sessions/${encodeURIComponent(sessionId)}/auto-archive`, {
		enabled
	} satisfies AutoArchiveRequest);
