import { cacheTtlMs } from './cacheTtl';

const MIN = 60;
const TTL_MARGIN_SECS = 2 * MIN;
export const DEFAULT_MAX_TICKS = 6;
export const MIN_INTERVAL_SECS = MIN;

/** Must match the server's `keepalive::TICK_MARKER`. */
export const TICK_MARKER = '[cctui keep-alive';

/** The server's `timer_prompt`: the tick marker, so the wake never counts as a
 *  human message, then what the agent asked to be told. */
const TIMER_WAKE = /^\s*\[cctui keep-alive timer [^\]\n]*\]([\s\S]*)$/;

/** What the agent's own timer tells it, or null for any other text. */
export function timerWake(text: string): string | null {
	return TIMER_WAKE.exec(text)?.[1].trim() ?? null;
}

export function looksKeepaliveTick(text: string): boolean {
	return text.trimStart().startsWith(TICK_MARKER) && timerWake(text) === null;
}

export function defaultIntervalSecs(adapterId: string | null, model: string | null): number {
	return Math.max(MIN_INTERVAL_SECS, cacheTtlMs(adapterId, model) / 1000 - TTL_MARGIN_SECS);
}

export function intervalOptionsSecs(adapterId: string | null, model: string | null): number[] {
	const ttlSecs = cacheTtlMs(adapterId, model) / 1000;
	const fixed = [3 * MIN, 5 * MIN, 10 * MIN, 15 * MIN, 28 * MIN, 45 * MIN, 58 * MIN];
	const all = new Set([defaultIntervalSecs(adapterId, model), ...fixed.filter((s) => s < ttlSecs)]);
	return [...all].sort((a, b) => a - b);
}

export function formatIntervalSecs(secs: number): string {
	if (secs % 3600 === 0) return `${secs / 3600}h`;
	if (secs >= 3600) return `${Math.floor(secs / 3600)}h${String(Math.round((secs % 3600) / 60)).padStart(2, '0')}`;
	return `${Math.round(secs / 60)}m`;
}

export const MAX_TICKS_OPTIONS = [1, 3, 6, 12, 24, 0] as const;
