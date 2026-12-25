import { now as clockNow } from '#lib/clock.svelte.ts';
import { worstResetUrgency } from '#lib/components/molecules/limit-reset.ts';
import {
	useAccounts,
	useAllAccountsUsage,
	useUsageLedger,
	type AccountUsageEntry
} from '#lib/queries/index.ts';
import { m } from '#lib/paraglide/messages.js';
import { settings } from '#lib/settings.svelte.ts';
import {
	batteryEntries,
	capsOf,
	entryReadings,
	fullestWindow,
	worstReading,
	type BatteryEntry,
	type GaugeReading,
	type GaugeWindow
} from './accounts.ts';

export interface GaugeRow {
	entry: BatteryEntry;
	readings: GaugeReading[];
	/** The usage row the readings come from. */
	usage: AccountUsageEntry[];
}

export const windowShort = (w: GaugeWindow) =>
	w === 'session' ? m.usage_battery_five_hour() : m.usage_gauge_weekly_short();

export const readingText = (r: GaugeReading) => `${windowShort(r.window)} ${r.pct}%`;

/** Call during component init. */
export function useUsageGauge(which: 'pinned' | 'all' = 'pinned') {
	const usage = useAllAccountsUsage(() => true);
	const accounts = useAccounts();

	const capOf = $derived(capsOf(accounts.data));
	const rows = $derived<GaugeRow[]>(
		batteryEntries(usage.data, which).map((entry) => ({
			entry,
			readings: entryReadings(entry, capOf),
			usage: (usage.data ?? []).filter((u) => u.account_id === entry.providerId)
		}))
	);
	const worst = $derived(worstReading(rows.flatMap((r) => r.readings)));
	const resetWarn = $derived(
		worstResetUrgency(usage.data, clockNow(60_000), settings.limitResetWarnDays)
	);

	return {
		get rows() {
			return rows;
		},
		get worst() {
			return worst;
		},
		/** How soon the next claimable limit reset of any account expires. */
		get resetWarn() {
			return resetWarn;
		}
	};
}

/** [`fullestWindow`] by credential, as the usage comes in. Call during component init. */
export function useFullestWindow(enabled: () => boolean) {
	const usage = useAllAccountsUsage(enabled);
	return (credId: string) => fullestWindow(usage.data, credId);
}

const HOUR_MS = 3_600_000;

/** The quota ledger of the last seven days. The start is rounded up to the hour:
 *  every view asks for the same range and shares one request, and a reset of
 *  just over a week ago stays out. */
export function useWeekLedger() {
	const from = new Date((Math.ceil(Date.now() / HOUR_MS) - 7 * 24) * HOUR_MS).toISOString();
	return useUsageLedger(() => from);
}
