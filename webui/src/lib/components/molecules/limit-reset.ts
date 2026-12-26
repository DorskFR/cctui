import { formatTimestamp } from '@dorsk/tsumikit';
import type { AccountUsageEntry, LimitResetEntry, LimitResetStatus } from '#lib/queries/index.ts';
import { m } from '#lib/paraglide/messages.js';
import { providerHref } from '#lib/components/organisms/accounts/account-page/account-nav.logic.ts';
import { countdown } from '#lib/stats/accounts.ts';

/** The at-wall program: it comes back at its `expires_at`, it never expires. */
const AT_WALL = 'juniper_tide';

/** Button label: the Codex credit's title or the Claude grant's label when there
 *  is one, else the generic verb. */
export function limitResetLabel(s: LimitResetStatus): string {
	return s.title ? m.sessions_limit_reset_credit({ title: s.title }) : m.sessions_limit_reset();
}

/** A `cedar_ember` grant rather than a Codex credit or the at-wall program: it
 *  has an expiry and its own claim rules. */
function isGrant(s: LimitResetStatus): boolean {
	return s.requires_limit !== undefined || (s.clears?.length ?? 0) > 0;
}

function date(iso: string): string {
	return formatTimestamp(iso, 'date');
}

/** Why the button is disabled: the upstream reason, then a grant's expiry (or the
 *  next window), else a generic line. Empty when the reset is claimable. */
export function limitResetHint(s: LimitResetStatus): string {
	if (s.available) return '';
	const lines: string[] = [];
	if (s.ineligible_reason) lines.push(m.sessions_limit_reset_reason({ reason: s.ineligible_reason }));
	if (isGrant(s)) {
		if (s.requires_limit) lines.push(m.sessions_limit_reset_requires_limit());
		if (s.next_available_at) lines.push(m.sessions_limit_reset_expires({ date: date(s.next_available_at) }));
	} else if (s.next_available_at) {
		lines.push(m.sessions_limit_reset_next({ time: formatTimestamp(s.next_available_at, 'datetime') }));
	}
	if (lines.length === 0) lines.push(m.sessions_limit_reset_unavailable());
	return lines.join('\n');
}

function windowLabel(key: string): string {
	if (key === 'five_hour') return m.sessions_limit_reset_window_5h();
	if (key.startsWith('seven_day')) return m.sessions_limit_reset_window_weekly();
	return key;
}

/** What a claim refills, for the confirm dialog. Empty when upstream did not say. */
export function limitResetClears(s: LimitResetStatus): string {
	const windows = [...new Set((s.clears ?? []).map(windowLabel))];
	return windows.length === 0 ? '' : m.sessions_limit_reset_clears({ windows: windows.join(' + ') });
}

/** An entry's own name: upstream's title, else the at-wall program's, else the
 *  generic verb. */
export function resetTitle(e: LimitResetEntry): string {
	if (e.title) return e.title;
	return e.id === AT_WALL ? m.limit_resets_at_wall() : m.sessions_limit_reset();
}

/** The windows an entry refills. Empty when upstream named none — which a row
 *  must render as nothing rather than as "restores nothing". */
export function resetRestores(e: LimitResetEntry): string {
	const windows = [...new Set(e.restores.map(windowLabel))];
	return windows.join(' + ');
}

/** When an entry expires, or when the at-wall program comes back. */
export function resetExpiry(e: LimitResetEntry): string {
	if (!e.expires_at) return '';
	return e.id === AT_WALL
		? m.sessions_limit_reset_next({ time: formatTimestamp(e.expires_at, 'datetime') })
		: m.sessions_limit_reset_expires({ date: date(e.expires_at) });
}

/** Why a row's button is disabled. Empty when the entry is usable. */
export function resetReason(e: LimitResetEntry): string {
	if (e.usable) return '';
	const lines: string[] = [];
	if (e.unusable_reason) lines.push(m.sessions_limit_reset_reason({ reason: e.unusable_reason }));
	if (e.requires_limit) lines.push(m.sessions_limit_reset_requires_limit());
	if (lines.length === 0) lines.push(m.sessions_limit_reset_unavailable());
	return lines.join('\n');
}

/** The entry whose expiry comes first, which is the one the card names. Entries
 *  with no expiry lose to any that has one, the at-wall program to all. */
export function nextResetToExpire(entries: LimitResetEntry[]): LimitResetEntry | null {
	const grants = entries.filter((e) => e.id !== AT_WALL);
	const dated = grants.filter((e) => e.expires_at);
	if (dated.length > 0) {
		return dated.reduce((a, b) =>
			Date.parse(a.expires_at as string) <= Date.parse(b.expires_at as string) ? a : b
		);
	}
	return grants[0] ?? entries[0] ?? null;
}

/** The card icon's tooltip: the next reset to expire and its date, how many more
 *  there are, then why nothing can be claimed right now. */
export function limitResetTooltip(
	entries: LimitResetEntry[],
	status: LimitResetStatus | null
): string {
	const lines: string[] = [];
	const next = nextResetToExpire(entries);
	if (next) {
		const title = resetTitle(next);
		const expiry = resetExpiry(next);
		lines.push(expiry ? m.limit_resets_next({ title, expiry }) : title);
		if (entries.length > 1) lines.push(m.limit_resets_more({ n: entries.length - 1 }));
	}
	if (status && !status.available) {
		const hint = limitResetHint(status);
		if (hint) lines.push(hint);
	}
	if (lines.length === 0) return status ? limitResetLabel(status) : '';
	return lines.join('\n');
}

const DAY_MS = 86_400_000;

export type ResetUrgency = 'none' | 'soon' | 'imminent';

/** The claimable resets of one or more usage rows, as the chip shows them. */
export interface ResetSummary {
	/** Claims held: one per entry, or a grant's `resets_left`. */
	count: number;
	/** The reset the chip names: the soonest to expire, else the first. */
	entry: LimitResetEntry;
	accountId: string;
	providerId: string;
	msLeft: number | null;
	urgency: ResetUrgency;
}

export function resetUrgency(msLeft: number | null, warnDays: number): ResetUrgency {
	if (msLeft === null || msLeft <= 0) return 'none';
	if (msLeft <= DAY_MS) return 'imminent';
	return msLeft <= warnDays * DAY_MS ? 'soon' : 'none';
}

const expiryAt = (e: LimitResetEntry): number | null => {
	const at = e.expires_at ? Date.parse(e.expires_at) : Number.NaN;
	return Number.isFinite(at) ? at : null;
};

/** How close one entry is to expiring; the at-wall program never expires. */
export function entryUrgency(e: LimitResetEntry, now: number, warnDays: number): ResetUrgency {
	if (e.id === AT_WALL) return 'none';
	const at = expiryAt(e);
	return resetUrgency(at === null ? null : at - now, warnDays);
}

/** Null when the rows hold nothing to claim. The at-wall program recurs rather
 *  than expires, so it is not counted; an already expired entry is gone. */
export function resetSummary(
	rows: AccountUsageEntry[],
	now: number,
	warnDays: number
): ResetSummary | null {
	let count = 0;
	let best: { row: AccountUsageEntry; entry: LimitResetEntry; at: number | null } | null = null;
	for (const row of rows) {
		for (const entry of row.limit_resets ?? []) {
			if (entry.id === AT_WALL) continue;
			const at = expiryAt(entry);
			if (at !== null && at <= now) continue;
			count += Math.max(1, entry.resets_left ?? 1);
			if (!best || (at !== null && (best.at === null || at < best.at))) best = { row, entry, at };
		}
	}
	if (!best) return null;
	const msLeft = best.at === null ? null : best.at - now;
	return {
		count,
		entry: best.entry,
		accountId: best.row.account,
		providerId: best.row.account_id,
		msLeft,
		urgency: resetUrgency(msLeft, warnDays)
	};
}

const RANK: Record<ResetUrgency, number> = { none: 0, soon: 1, imminent: 2 };

/** The most pressing expiry across every account's usage rows. */
export function worstResetUrgency(
	rows: AccountUsageEntry[] | null | undefined,
	now: number,
	warnDays: number
): ResetUrgency {
	let worst: ResetUrgency = 'none';
	for (const r of rows ?? []) {
		const u = resetSummary([r], now, warnDays)?.urgency ?? 'none';
		if (RANK[u] > RANK[worst]) worst = u;
	}
	return worst;
}

export function resetTimeLeft(s: ResetSummary): string | null {
	if (s.msLeft === null) return null;
	return s.urgency === 'none' ? `${Math.round(s.msLeft / DAY_MS)}d` : countdown(s.msLeft);
}

/** Always names the soonest expiry: "2d" and "41d" must not read the same. */
export function resetChipText(s: ResetSummary): string {
	const head = m.reset_soon_count({ n: s.count });
	const time = resetTimeLeft(s);
	return time === null ? head : `${head} · ${time}`;
}

export function resetChipTitle(s: ResetSummary): string {
	const lines = [resetTitle(s.entry)];
	const restores = resetRestores(s.entry);
	if (restores) lines.push(m.sessions_limit_reset_clears({ windows: restores }));
	const time = resetTimeLeft(s);
	if (time !== null) {
		lines.push(
			s.count > 1
				? m.reset_soon_next_expires({ count: m.reset_soon_count({ n: s.count }), time })
				: m.reset_soon_expires({ time })
		);
	}
	const expiry = resetExpiry(s.entry);
	if (expiry) lines.push(expiry);
	if (s.entry.requires_limit) lines.push(m.sessions_limit_reset_requires_limit());
	if (s.count > 1 && time === null) lines.push(m.reset_soon_count({ n: s.count }));
	return lines.join('\n');
}

/** The provider's Limit resets page. */
export const resetsHref = (s: ResetSummary): string => providerHref(s.accountId, s.providerId, 'resets');
