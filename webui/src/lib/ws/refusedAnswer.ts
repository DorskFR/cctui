import { m } from '#lib/paraglide/messages.js';

/** Why an "Allow" or "Deny" reached no question, by the server's word for it
 *  (`open_prompts.rs` and `on_permission_response` in cctui-server-sessions). */
export function refusedAnswer(error: string): string {
	switch (error) {
		case 'permission_not_pending':
			return m.permission_refused_gone();
		case 'permission_session_gone':
			return m.permission_refused_session_gone();
		case 'permission_unbound':
			return m.permission_refused_old_daemon();
		case 'Permission response forbidden':
			return m.permission_refused_forbidden();
		case 'Permission response could not be delivered':
			return m.permission_refused_undelivered();
		default:
			return m.permission_refused_other({ error });
	}
}
