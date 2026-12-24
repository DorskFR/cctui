import { describe, expect, it } from 'vitest';
import {
	defaultIntervalSecs,
	formatIntervalSecs,
	intervalOptionsSecs,
	looksKeepaliveTick
} from './keepalive';

describe('defaultIntervalSecs', () => {
	it('is the provider TTL minus two minutes', () => {
		expect(defaultIntervalSecs('claude-code', 'claude-opus-5')).toBe(58 * 60);
		expect(defaultIntervalSecs('codex', 'gpt-5.6-codex')).toBe(28 * 60);
		expect(defaultIntervalSecs('codex', 'gpt-5.5')).toBe(3 * 60);
		expect(defaultIntervalSecs(null, null)).toBe(3 * 60);
	});

	it('is always offered by the picker, which never exceeds the TTL', () => {
		for (const [a, mdl] of [
			['claude-code', null],
			['codex', 'gpt-5.6'],
			['codex', null]
		] as const) {
			const opts = intervalOptionsSecs(a, mdl);
			expect(opts).toContain(defaultIntervalSecs(a, mdl));
			expect([...opts].sort((x, y) => x - y)).toEqual(opts);
			expect(new Set(opts).size).toBe(opts.length);
		}
		expect(intervalOptionsSecs('codex', null)).toEqual([3 * 60]);
	});
});

describe('formatIntervalSecs', () => {
	it('renders minutes and hours compactly', () => {
		expect(formatIntervalSecs(180)).toBe('3m');
		expect(formatIntervalSecs(58 * 60)).toBe('58m');
		expect(formatIntervalSecs(3600)).toBe('1h');
		expect(formatIntervalSecs(90 * 60)).toBe('1h30');
	});
});

describe('looksKeepaliveTick', () => {
	it('recognises the server marker only', () => {
		expect(looksKeepaliveTick('[cctui keep-alive 2026-09-24T12:00:00Z] Cache keep-alive tick.')).toBe(true);
		expect(looksKeepaliveTick('  [cctui keep-alive x]')).toBe(true);
		expect(looksKeepaliveTick('keep-alive please')).toBe(false);
		expect(looksKeepaliveTick('')).toBe(false);
	});
});
