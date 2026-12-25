import { afterAll, expect, it } from 'vitest';
import {
	DEFAULT_MAX_TICKS,
	MAX_TICKS_OPTIONS,
	defaultIntervalSecs,
	formatIntervalSecs,
	intervalOptionsSecs,
	looksKeepaliveTick,
	timerWake
} from './keepalive';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 5) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

/** Harness, model, minutes its cache lives, minutes between ticks that are offered. */
const CACHES: [string | null, string | null, number, number[]][] = [
	['claude-code', null, 60, [3, 5, 10, 15, 28, 45, 58]], ['codex', 'gpt-5.6-codex', 30, [3, 5, 10, 15, 28]],
	['codex', 'gpt-5.5', 5, [3]], ['codex', null, 5, [3]], ['gemini', 'x', 5, [3]], [null, null, 5, [3]]
];

// The tick comes two minutes before the cache dies, and only shorter pauses are offered.
it('offers pauses the cache survives', () => {
	for (const [adapter, model, ttl, minutes] of CACHES) {
		same(adapter, defaultIntervalSecs(adapter, model), (ttl - 2) * 60);
		same(adapter, intervalOptionsSecs(adapter, model), minutes.map((n) => n * 60));
	}
	same('ticks', [DEFAULT_MAX_TICKS, MAX_TICKS_OPTIONS], [6, [1, 3, 6, 12, 24, 0]]);
	settle();
});

// Hours and minutes. Every whole minute from 0 to 25 hours.
it('writes a pause', () => {
	for (let n = 0; n <= 1500; n++) {
		const [h, m] = [Math.floor(n / 60), n % 60];
		same(n, formatIntervalSecs(n * 60), m === 0 ? `${h}h` : h === 0 ? `${m}m` : `${h}h${m < 10 ? '0' : ''}${m}`);
	}
	for (const [text, tick] of [['[cctui keep-alive x]', true], [' \n[cctui keep-alive', true], ['a [cctui keep-alive', false], ['', false]] as const)
		same(text, looksKeepaliveTick(text), tick);
	for (const [text, asked] of [
		['[cctui keep-alive timer 2026-12-25T09:00:00Z] check CI\nthen merge', 'check CI\nthen merge'], [' [cctui keep-alive timer x]', ''],
		['[cctui keep-alive 2026-12-25T09:00:00Z] Cache keep-alive tick.', null], ['said [cctui keep-alive timer x] y', null]
	] as const) {
		same(text, timerWake(text), asked);
		if (asked !== null) same(text, looksKeepaliveTick(text), false);
	}
	settle();
});
