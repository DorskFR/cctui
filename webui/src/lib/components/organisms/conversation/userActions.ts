import type { UserAction } from '@bindings/UserAction';
import { m } from '#lib/paraglide/messages.js';

export interface UserActionGroups {
	open: UserAction[];
	resolved: UserAction[];
	/** Those of `open` that wait for the user or for the end of Undo. */
	waiting: number;
	/** Those among them the agent cannot continue without. */
	blocking: number;
}

function stamp(iso: string | null | undefined): number {
	if (!iso) return 0;
	const t = new Date(iso).getTime();
	return Number.isNaN(t) ? 0 : t;
}

/**
 * Split a session's list into what the user still has to do and what is
 * already resolved. Re-sorts rather than trusting the payload order: the list
 * arrives from both an HTTP read and a ws push, and blocking items must lead
 * either way. `null` when nothing is open: resolved items only render
 * alongside open ones. One in `settling` was just answered and keeps its place
 * among the open ones for as long as the answer can be taken back. One in
 * `staying` was open when the user began to look at the list and keeps its place
 * for as long as they do: nothing may move under a finger.
 */
export function groupUserActions(
	list: UserAction[] | undefined,
	settling: ReadonlySet<string> = new Set(),
	staying: ReadonlySet<string> = new Set()
): UserActionGroups | null {
	const all = list ?? [];
	const waits = (a: UserAction) => a.status === 'open' || settling.has(a.id);
	const shown = (a: UserAction) => waits(a) || staying.has(a.id);
	const open = all
		.filter(shown)
		.sort((a, b) => {
			if (a.blocking !== b.blocking) return a.blocking ? -1 : 1;
			return stamp(a.created_at) - stamp(b.created_at);
		});
	const waiting = open.filter(waits);
	if (!waiting.length) return null;
	const resolved = all
		.filter((a) => !shown(a))
		.sort((a, b) => stamp(a.resolved_at) - stamp(b.resolved_at));
	return { open, resolved, waiting: waiting.length, blocking: waiting.filter((a) => a.blocking).length };
}

/** What was open since the user began to look at a list. */
export class SeenOpen {
	readonly ids = new Set<string>();

	note(list: readonly UserAction[] | undefined): void {
		for (const a of list ?? []) if (a.status === 'open') this.ids.add(a.id);
	}
}

/** The start of the server's note on an approval that is still to be applied. */
const NOT_YET = 'Approved, not applied yet';

/** An item's note, the server's own sentence in the language of the page. */
export const noteOf = ({ note }: Pick<UserAction, 'note'>): string =>
	note?.startsWith(NOT_YET) ? m.user_actions_not_yet() : (note ?? '');
