import type { SessionStats } from '@bindings/SessionStats';
import type { MachineResourcesRow } from '@bindings/MachineResourcesRow';
import type { SessionListItem } from '@bindings/SessionListItem';
import { settingsHref } from '#lib/components/organisms/settings/settings.logic.ts';

export type MetricKey = 'live' | 'needs_input' | 'machines' | 'sessions';

export interface MetricTileData {
	key: MetricKey;
	value: number;
	/** Smaller, fainter tail right after the value — the `/5` of `3/5`. */
	suffix?: string;
	warn?: boolean;
	/** Second number folded into the label (archived sessions). */
	sub?: number;
	href?: string;
}

export function machinesOnline(rows: readonly MachineResourcesRow[]): { online: number; total: number } {
	return { online: rows.filter((m) => m.liveness === 'online').length, total: rows.length };
}

/** The headline tiles, in display order; `machines` is absent on a server
 *  that starts none. */
export function buildMetricTiles(
	stats: SessionStats | undefined,
	machines: readonly MachineResourcesRow[] | null
): MetricTileData[] {
	const needs = stats?.needs_input ?? 0;
	const { online, total } = machinesOnline(machines ?? []);
	const tiles: MetricTileData[] = [
		{ key: 'live', value: stats?.live ?? 0, href: '/sessions' },
		{ key: 'needs_input', value: needs, warn: needs > 0, href: '/sessions' },
		{ key: 'machines', value: online, suffix: `/${total}`, href: settingsHref('accounts', 'machines') },
		{ key: 'sessions', value: stats?.total ?? 0, sub: stats?.archived ?? 0, href: '/sessions' }
	];
	return tiles.filter((t) => t.key !== 'machines' || machines !== null);
}

/** Where "Open" goes: straight to the one waiting session, else the list. */
export function needsInputHref(sessions: readonly Pick<SessionListItem, 'id' | 'attention'>[]): string {
	const waiting = sessions.filter((s) => s.attention === 'needs_input');
	return waiting.length === 1 ? `/sessions/${waiting[0].id}` : '/sessions';
}
