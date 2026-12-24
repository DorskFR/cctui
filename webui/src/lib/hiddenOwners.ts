import type { HiddenOwner } from '@bindings/HiddenOwner';
import type { HiddenOwnerKind } from '@bindings/HiddenOwnerKind';
import type { SessionListItem } from '@bindings/SessionListItem';

export const isHiddenOwner = (
	owners: readonly HiddenOwner[] | undefined,
	kind: HiddenOwnerKind,
	targetId: string
): boolean => (owners ?? []).some((o) => o.kind === kind && o.target_id === targetId);

export const canHideUser = (meId: string | null | undefined, userId: string): boolean =>
	!!meId && meId !== userId;

export const isHiddenSession = (s: Pick<SessionListItem, 'hidden'>): boolean => s.hidden === true;

/** With Show hidden off the server already omits hidden sessions; this keeps a
 *  stale cache entry from leaking one back in. */
export const visibleSessions = <T extends Pick<SessionListItem, 'hidden'>>(
	sessions: readonly T[],
	showHidden: boolean
): T[] => (showHidden ? [...sessions] : sessions.filter((s) => !isHiddenSession(s)));
