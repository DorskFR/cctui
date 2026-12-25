import type { AccountUsageEntry, OAuthAccount, UsagePace, UsageWindow } from '#lib/queries/index.ts';

/** Pace glyph of a window: under the linear pace, on it, or burning past it. */
export type PaceState = 'leaf' | 'neutral' | 'flame';

const LEAF_BELOW = 0.8;
const FLAME_ABOVE = 1.2;

export function paceState(pace: UsagePace | null | undefined): PaceState | null {
	if (!pace || !Number.isFinite(pace.ratio)) return null;
	if (pace.ratio < LEAF_BELOW) return 'leaf';
	if (pace.ratio > FLAME_ABOVE) return 'flame';
	return 'neutral';
}

/** Ms until the projected wall when it lands before the window resets — the
 *  "you will hit the limit before it refills" case; null otherwise. */
export function wallInMs(
	pace: UsagePace | null | undefined,
	resets: string | null | undefined,
	now: number
): number | null {
	if (!pace?.projected_wall_at || !resets) return null;
	const wall = Date.parse(pace.projected_wall_at);
	const reset = Date.parse(resets);
	if (!Number.isFinite(wall) || !Number.isFinite(reset) || wall >= reset) return null;
	return Math.max(0, wall - now);
}

/** Compact countdown: `38 min`, `2h10`, `3d 4h`. */
export function countdown(ms: number): string {
	const mins = Math.max(0, Math.round(ms / 60_000));
	if (mins < 60) return `${mins} min`;
	const hours = Math.floor(mins / 60);
	if (hours < 24) return `${hours}h${String(mins % 60).padStart(2, '0')}`;
	const days = Math.floor(hours / 24);
	return `${days}d ${hours % 24}h`;
}

/** The two bars of a battery, picked off a provider's windows. Dollar windows
 *  carry no quota share, so they read as unknown. */
export interface BatteryBars {
	fiveHour: UsageWindow | null;
	weekly: UsageWindow | null;
}

export function batteryBars(windows: UsageWindow[]): BatteryBars {
	const pick = (key: string) => windows.find((w) => w.key === key) ?? null;
	return { fiveHour: pick('session'), weekly: pick('weekly_all') };
}

export function barPct(w: UsageWindow | null): number | null {
	if (!w || !Number.isFinite(w.utilization)) return null;
	return Math.max(0, Math.min(100, Math.round(w.utilization)));
}

/** One battery per provider that reported at least one window, in account
 *  order, so the header can render and group them. */
export interface BatteryEntry {
	providerId: string;
	provider: string;
	account: string;
	accountName: string;
	bars: BatteryBars;
	windows: UsageWindow[];
}

/** A battery per provider with usage: the pinned ones for the header, where
 *  unpinning every provider makes the strip disappear, or `all`. */
export function batteryEntries(
	rows: AccountUsageEntry[] | null | undefined,
	which: 'pinned' | 'all' = 'pinned'
): BatteryEntry[] {
	return (rows ?? [])
		.filter((r) => (which === 'all' || r.header_pin) && r.windows.length > 0)
		.map((r) => ({
			providerId: r.account_id,
			provider: r.provider,
			account: r.account,
			accountName: r.account_name,
			bars: batteryBars(r.windows),
			windows: r.windows
		}));
}

/** Merge a pushed usage row into the batch cache, keeping each entry's identity
 *  fields (the push carries only the usage half of the row). Returns `old`
 *  unchanged when the account is not in the strip, so an unrelated push cannot
 *  churn the query cache. */
export function patchUsageEntries(
	old: AccountUsageEntry[] | undefined,
	accountId: string,
	usage: PushedUsage
): AccountUsageEntry[] | undefined {
	if (!old?.some((e) => e.account_id === accountId)) return old;
	return old.map((e) =>
		e.account_id === accountId ? { ...e, ...usage, account_id: e.account_id } : e
	);
}

/** The usage half of a row, as the `account_usage` push carries it. */
export type PushedUsage = Pick<
	AccountUsageEntry,
	'account_id' | 'provider' | 'usage' | 'windows' | 'age_secs' | 'limit_reset'
>;

export type GaugeWindow = 'session' | 'weekly_all';
export type GaugeTone = 'ok' | 'warn' | 'danger';

export const DEFAULT_SOFT_PCT = 80;

export interface GaugeReading {
	window: GaugeWindow;
	pct: number;
	tone: GaugeTone;
	resetsAt: string | null;
}

export type CapOf = (providerId: string, window: GaugeWindow) => number | null;

const TONE_RANK: Record<GaugeTone, number> = { ok: 0, warn: 1, danger: 2 };

export function gaugeTone(pct: number, cap: number | null): GaugeTone {
	if (pct >= 100) return 'danger';
	if (pct >= (cap ?? DEFAULT_SOFT_PCT)) return 'warn';
	return 'ok';
}

function reading(w: UsageWindow | null, window: GaugeWindow, cap: number | null): GaugeReading | null {
	const pct = barPct(w);
	if (w === null || pct === null) return null;
	return { window, pct, tone: gaugeTone(pct, cap), resetsAt: w.resets_at ?? null };
}

export function entryReadings(e: Pick<BatteryEntry, 'providerId' | 'bars'>, capOf: CapOf): GaugeReading[] {
	return [
		reading(e.bars.fiveHour, 'session', capOf(e.providerId, 'session')),
		reading(e.bars.weekly, 'weekly_all', capOf(e.providerId, 'weekly_all'))
	].filter((r): r is GaugeReading => r !== null);
}

/** Most severe tone first, then the fullest window. */
export function worstReading(readings: GaugeReading[]): GaugeReading | null {
	let worst: GaugeReading | null = null;
	for (const r of readings) {
		if (
			!worst ||
			TONE_RANK[r.tone] > TONE_RANK[worst.tone] ||
			(r.tone === worst.tone && r.pct > worst.pct)
		)
			worst = r;
	}
	return worst;
}

/** The caps the user set, by credential. */
export const capsOf =
	(accounts: readonly OAuthAccount[] | undefined): CapOf =>
	(providerId, window) =>
		accounts?.flatMap((a) => a.providers).find((p) => p.id === providerId)?.soft_limits?.[window]
			?.cap_pct ?? null;

/** The one number an account picker shows: the reading the header would show
 *  for this credential, else the fullest window of a provider with neither a
 *  5h nor a weekly one. A spend has no share, so it has no number. */
export function headlinePct(windows: UsageWindow[], capOf: CapOf, providerId: string): number | null {
	const bars = batteryBars(windows);
	const worst = worstReading(entryReadings({ providerId, bars }, capOf));
	if (worst) return worst.pct;
	return windows.reduce<number | null>((max, w) => {
		const pct = w.kind === 'usd' ? null : barPct(w);
		return pct !== null && (max === null || pct > max) ? pct : max;
	}, null);
}

/** How full the fullest window of a credential is, in percent; `null` where the
 *  viewer may not see its use. */
export function fullestWindow(usage: AccountUsageEntry[] | undefined, credId: string): number | null {
	const windows = usage?.find((u) => u.account_id === credId)?.windows ?? [];
	return windows.length ? Math.max(...windows.map((w) => w.utilization ?? 0)) : null;
}
