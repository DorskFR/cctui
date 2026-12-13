// Pure helpers for the dispatchers page — no Svelte/reactive state, so they live
// outside the component and are unit-testable on their own.
import type { Column } from '@dorsk/tsumikit';
import type { MeResponse } from '@bindings/MeResponse';
import type { UserDispatcher } from '#lib/queries/index.ts';
import { m } from '#lib/paraglide/messages.js';

/** Human-readable liveness label, factoring in whether a WS is connected. A
 *  dispatcher whose key expired cannot take a dispatch, so that wins over a
 *  socket the server has not closed yet. */
export function livenessLabel(d: UserDispatcher, keyExpired = false): string {
	if (keyExpired) return m.dispatch_liveness_key_expired();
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

/** Tone for the liveness badge — an expired key danger, `connected`/`online`
 *  positive, `stale` cautionary, `offline` neutral. */
export function livenessTone(d: UserDispatcher, keyExpired = false): 'ok' | 'warn' | 'neutral' | 'danger' {
	if (keyExpired) return 'danger';
	if (d.connected || d.liveness === 'online') return 'ok';
	if (d.liveness === 'stale') return 'warn';
	return 'neutral';
}

export type KeyExpiry =
	| { state: 'never' }
	| { state: 'unknown' }
	| { state: 'expiring' | 'expired'; at: string };

/** Where a dispatcher key stands against its expiry at `now`. `null` never
 *  expires; a missing or unparsable value is unknown, never "expiring". */
export function keyExpiry(expiresAt: string | null | undefined, now: number = Date.now()): KeyExpiry {
	if (expiresAt === null) return { state: 'never' };
	const at = expiresAt === undefined ? Number.NaN : Date.parse(expiresAt);
	if (Number.isNaN(at)) return { state: 'unknown' };
	return { state: at <= now ? 'expired' : 'expiring', at: expiresAt as string };
}

/** An expiry instant in the UI language, with its zone; a value the browser
 *  cannot read is shown as given rather than thrown on. */
export function formatExpiry(at: string, locale: string, timeZone?: string): string {
	if (Number.isNaN(Date.parse(at))) return at;
	return new Intl.DateTimeFormat(locale, {
		year: 'numeric',
		month: 'short',
		day: 'numeric',
		hour: 'numeric',
		minute: '2-digit',
		timeZoneName: 'short',
		timeZone
	}).format(new Date(at));
}

const UNITS: [Intl.RelativeTimeFormatUnit, number, number][] = [
	['second', 1, 60],
	['minute', 60, 60],
	['hour', 3_600, 24],
	['day', 86_400, 31]
];

/** "in 29d" / "1m ago" in the UI language, rounded to the nearest unit (so
 *  59m40s reads "1h"); past a month, the date. English keeps the narrow form
 *  the rest of the UI uses; narrow French writes signs ("+29 j"), so French
 *  takes the short one ("dans 29 j"). An unreadable value is shown as given.
 *  `pastOnly` clamps a time that can only be past (last seen) at `now`, so a
 *  server clock running ahead never reads "in 2s". */
export function relativeLabel(
	at: string,
	now: number,
	locale: string,
	{ pastOnly = false }: { pastOnly?: boolean } = {}
): string {
	const parsed = Date.parse(at);
	if (Number.isNaN(parsed)) return at;
	const instant = pastOnly ? Math.min(parsed, now) : parsed;
	const seconds = (instant - now) / 1_000;
	const style = locale.startsWith('en') ? 'narrow' : 'short';
	const rtf = new Intl.RelativeTimeFormat(locale, { style, numeric: 'always' });
	for (const [unit, size, limit] of UNITS) {
		const n = Math.round(seconds / size);
		if (Math.abs(n) < limit) return rtf.format(pastOnly && n === 0 ? -0 : n, unit);
	}
	return new Intl.DateTimeFormat(locale, { dateStyle: 'medium' }).format(new Date(at));
}

/** Why the session may not enroll a permanent key. */
export type Refusal = 'not_sign_in' | 'missing_scopes' | 'missing_enroll' | 'both';
export type PermanentChoice = { available: boolean; preselect: boolean; refusal: Refusal | null };
type MeFacts = Partial<Pick<MeResponse, 'can_provision' | 'sign_in' | 'full_scopes' | 'key_expires_at'>>;

/** Whether the enroll form may offer a permanent key, from `/me`, and which
 *  condition fails when it may not. Unknown is treated as unavailable. */
export function permanentChoice(me: MeFacts | undefined): PermanentChoice {
	const available = me?.can_provision === true;
	if (available || !me) return { available, preselect: available, refusal: null };
	const refusal: Refusal =
		!me.sign_in && !me.full_scopes
			? 'both'
			: !me.sign_in
				? 'not_sign_in'
				: me.full_scopes
					? 'missing_enroll'
					: 'missing_scopes';
	return { available, preselect: false, refusal };
}

export type Lifetime = { kind: 'permanent' } | { kind: 'never' } | { kind: 'expires'; at: string };

/** How long the key this form enrolls will live: permanent when ticked and
 *  allowed, otherwise as long as the key the session is signed in with. */
export function enrolledLifetime(me: MeFacts | undefined, permanent: boolean): Lifetime | null {
	if (permanent && me?.can_provision) return { kind: 'permanent' };
	if (!me) return null;
	return me.key_expires_at ? { kind: 'expires', at: me.key_expires_at } : { kind: 'never' };
}

/** Below this the fixed columns leave the name too little room, so rows stack. */
export const STACK_BELOW = '60rem';

/** The dispatcher table's columns. Under `STACK_BELOW` the rows stack into cards: the
 *  name, with Rename and Remove beside it, titles the card, and the rest stays on
 *  its meta line. */
export function dispatcherColumns(): Column<UserDispatcher>[] {
	return [
		{ key: 'name', label: m.dispatch_col_name(), role: 'title', truncate: true },
		{ key: 'kind', label: m.dispatch_col_type(), width: '8rem', role: 'meta' },
		{ key: 'status', label: m.dispatch_col_status(), width: '8rem', role: 'meta' },
		{ key: 'key', label: m.dispatch_col_key(), width: '10rem', hideBelow: 'lg', truncate: true, role: 'meta' },
		{ key: 'expires', label: m.dispatch_col_expires(), width: '9rem', role: 'meta' },
		{ key: 'seen', label: m.dispatch_col_last_seen(), width: '9rem', hideBelow: 'md', role: 'meta' }
	];
}
