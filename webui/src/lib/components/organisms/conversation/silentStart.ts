import type { AgentEvent } from '@bindings/AgentEvent';
import type { SessionListItem } from '@bindings/SessionListItem';

export const SILENT_AFTER_MS = 60_000;

export type StartedSession = Pick<
	SessionListItem,
	| 'status'
	| 'origin'
	| 'metadata'
	| 'attention'
	| 'hibernated'
	| 'ended_at'
	| 'registered_at'
	| 'last_message_at'
	| 'last_tool_at'
>;

/** Whether the first message still waits after a minute, as far as a list can
 *  tell: the start of any answer sets `last_message_at`. */
export function firstMessageWaits(s: StartedSession, now: number): boolean {
	const since = silentSince(s, []);
	return since !== null && now - since >= SILENT_AFTER_MS;
}

/** What the user sent and the markers cctui adds do not come from the harness. */
function fromHarness(e: AgentEvent): boolean {
	return e.type !== 'reply' && !(e.type === 'text' && e.kind === 'system_marker');
}

/**
 * A `working` bucket does not count as life: Claude Code can list a worker as
 * busy from its launch on, before it has done anything. A turn that really
 * began has its prompt in the transcript, in every harness.
 */
export function silentSince(s: StartedSession, events: readonly AgentEvent[]): number | null {
	if ((s.metadata as Record<string, unknown> | null)?.first_prompt !== true) return null;
	if (s.origin === 'foreign' || s.hibernated || s.ended_at) return null;
	if (s.status !== 'new' && s.status !== 'active' && s.status !== 'inactive') return null;
	if (s.attention === 'needs_input' || s.last_message_at || s.last_tool_at) return null;
	if (events.some(fromHarness)) return null;
	const at = s.registered_at ? Date.parse(s.registered_at) : Number.NaN;
	return Number.isFinite(at) ? at : null;
}
