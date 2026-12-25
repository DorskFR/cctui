import { describe, expect, it } from 'vitest';
import { clampColdHoldMinTokens, DEFAULT_COLD_HOLD_MIN_TOKENS } from './coldHold';

describe('the size below which a message is never held', () => {
	it('keeps a whole number from 0 and falls back to the default otherwise', () => {
		expect(clampColdHoldMinTokens(0)).toBe(0);
		expect(clampColdHoldMinTokens(50_000.4)).toBe(50_000);
		for (const bad of [undefined, null, -1, Number.NaN, '5']) {
			expect(clampColdHoldMinTokens(bad)).toBe(DEFAULT_COLD_HOLD_MIN_TOKENS);
		}
	});
});
