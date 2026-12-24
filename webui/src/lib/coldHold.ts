/** Mirrors `DEFAULT_MIN_TOKENS` in the server's `cold_gate.rs`. */
export const DEFAULT_COLD_HOLD_MIN_TOKENS = 20_000;

/** 0 holds every message to a session whose cache has expired. */
export function clampColdHoldMinTokens(v: unknown): number {
	if (typeof v !== 'number' || !Number.isFinite(v) || v < 0) return DEFAULT_COLD_HOLD_MIN_TOKENS;
	return Math.round(v);
}
