import { m } from '#lib/paraglide/messages.js';
import { withUserSpan } from '#lib/telemetry.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { ws } from '#lib/ws.svelte.ts';

/** False when nothing went out: the prompt stays, and the user is told. */
export function answerPermission(session: string, request: string, allow: boolean, option?: string): boolean {
	const sent = withUserSpan(
		'ui.permission.respond',
		{ 'cctui.session_id': session, 'cctui.permission.behavior': allow ? 'allow' : 'deny' },
		() => ws.respondPermission(session, request, allow, option)
	);
	if (!sent) toasts.error(m.waiting_not_sent());
	return sent;
}
