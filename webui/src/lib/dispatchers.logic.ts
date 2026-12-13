// Pure helpers for the dispatchers page — no Svelte/reactive state, so they live
// outside the component and are unit-testable on their own.
import type { Column } from '@dorsk/tsumikit';
import type { UserDispatcher } from '#lib/queries/index.ts';
import { m } from '#lib/paraglide/messages.js';

/** Human-readable liveness label, factoring in whether a WS is connected. */
export function livenessLabel(d: UserDispatcher): string {
	if (d.connected) return m.dispatch_liveness_connected();
	switch (d.liveness) {
		case 'online':
			return m.dispatch_liveness_online();
		case 'stale':
			return m.dispatch_liveness_stale();
		case 'offline':
			return m.dispatch_liveness_offline();
		default:
			return d.liveness; // online | stale | offline (last_seen-derived)
	}
}

/** Tone for the liveness badge — `connected`/`online` positive, `stale`
 *  cautionary, `offline` neutral. */
export function livenessTone(d: UserDispatcher): 'ok' | 'warn' | 'neutral' {
	if (d.connected || d.liveness === 'online') return 'ok';
	if (d.liveness === 'stale') return 'warn';
	return 'neutral';
}

export type KeyExpiry = { state: 'never' } | { state: 'expiring' | 'expired'; at: string };

/** Where a dispatcher key stands against its expiry at `now`. */
export function keyExpiry(expiresAt: string | null, now: number = Date.now()): KeyExpiry {
	if (expiresAt === null) return { state: 'never' };
	return { state: Date.parse(expiresAt) <= now ? 'expired' : 'expiring', at: expiresAt };
}

export type PermanentChoice = { available: boolean; preselect: boolean };

/** Whether the enroll form may offer a permanent key, from `/me`'s
 *  `can_provision`; unknown is treated as unavailable. */
export function permanentChoice(canProvision: boolean | undefined): PermanentChoice {
	const available = canProvision === true;
	return { available, preselect: available };
}

/** The dispatcher table's columns. Under 48rem the rows stack into cards: the
 *  name titles the card and status and expiry stay on its meta line. */
export function dispatcherColumns(): Column<UserDispatcher>[] {
	return [
		{ key: 'name', label: m.dispatch_col_name(), role: 'title' },
		{ key: 'kind', label: m.dispatch_col_type(), width: '8rem', role: 'meta' },
		{ key: 'status', label: m.dispatch_col_status(), width: '8rem', role: 'meta' },
		{ key: 'key', label: m.dispatch_col_key(), hideBelow: 'md', truncate: true, role: 'detail' },
		{ key: 'expires', label: m.dispatch_col_expires(), width: '9rem', role: 'meta' },
		{ key: 'seen', label: m.dispatch_col_last_seen(), width: '9rem', hideBelow: 'md', role: 'meta' }
	];
}
