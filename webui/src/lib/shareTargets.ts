import type { SessionListItem } from '@bindings/SessionListItem';
import { nestsUnderParent } from '#lib/followup.ts';
import { drafts } from '#lib/drafts.ts';
import { sessionLabel } from '#lib/sessionLabel.ts';

/** Sent on `window` with a `ShareTarget[]`: a native shell offers these by name in the system's share menu. */
export const SHARE_TARGETS_EVENT = 'cctui:share-targets';
export const SHARE_TARGETS_MAX = 8;

const RECENT_SESSIONS = 'cctui_recent_sessions';
const RECENT_MAX = 12;
const PINNED_FIRST = 4;

export interface ShareTarget {
	id: string;
	name: string;
}

/** The sessions opened on this device, newest first. */
export function recentSessions(): string[] {
	return drafts.get(RECENT_SESSIONS).split(',').filter(Boolean);
}

export function rememberSession(id: string): void {
	const next = [id, ...recentSessions().filter((r) => r !== id)].slice(0, RECENT_MAX);
	drafts.set(RECENT_SESSIONS, next.join(','));
}

const time = (s: SessionListItem) => Date.parse(s.last_message_at ?? s.registered_at ?? '') || 0;

/** Sessions something can be shared to: some pinned ones, the last opened, other pinned ones, then the latest activity. */
export function shareableSessions(sessions: readonly SessionListItem[], recent: readonly string[]): SessionListItem[] {
	const open = sessions.filter(
		(s) => !s.hidden && !nestsUnderParent(s) && !['archived', 'draft', 'queued'].includes(s.status)
	);
	const byTime = [...open].sort((a, b) => time(b) - time(a));
	const seen = (s: SessionListItem) => recent.indexOf(s.id);
	const last = open.filter((s) => seen(s) >= 0).sort((a, b) => seen(a) - seen(b));
	const pinned = [...last, ...byTime].filter((s) => s.pinned);
	return [...new Set([...[...new Set(pinned)].slice(0, PINNED_FIRST), ...last, ...pinned, ...byTime])];
}

export function shareTargets(sessions: readonly SessionListItem[], recent: readonly string[]): ShareTarget[] {
	return shareableSessions(sessions, recent)
		.slice(0, SHARE_TARGETS_MAX)
		.map((s) => ({ id: s.id, name: sessionLabel(s) }));
}
