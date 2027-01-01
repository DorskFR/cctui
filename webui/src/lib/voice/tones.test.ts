import { afterEach, describe, expect, it, vi } from 'vitest';
import { renderTone, sessionPitch, TonePlayer, TONES } from './tones';

const RATE = 48_000;
const ms = (n: number) => (n * RATE) / 1000;
/** How strong one pitch is in a stretch of samples. */
const level = (s: Float32Array, hz: number) => {
	let [re, im] = [0, 0];
	s.forEach((v, i) => {
		re += v * Math.cos((2 * Math.PI * hz * i) / RATE);
		im += v * Math.sin((2 * Math.PI * hz * i) / RATE);
	});
	return Math.hypot(re, im) / s.length;
};

describe('voice tones', () => {
	for (const [name, taps] of Object.entries(TONES)) {
		it(`"${name}" is short, low and soft, and starts and ends without a click`, () => {
			const s = renderTone(taps, RATE);
			const long = name === 'mute' || name === 'unmute';
			expect(s.length).toBeLessThan(ms(long ? 800 : 450));
			if (long) expect(s.length, 'nobody takes it for another').toBeGreaterThan(ms(700));
			const peak = Math.max(...s.map(Math.abs));
			expect(peak).toBeGreaterThan(0.1);
			expect(peak).toBeLessThan(0.3);
			const step = Math.max(...s.map((v, i) => Math.abs(v - (s[i - 1] ?? 0))));
			expect(step).toBeLessThan(peak / 5);
			expect(Math.abs(s[0])).toBeLessThan(0.001);
			expect(Math.abs(s.at(-1) ?? 1)).toBeLessThan(0.001);
			for (const { hz } of taps) {
				expect(hz).toBeGreaterThanOrEqual(200);
				expect(hz).toBeLessThanOrEqual(450);
			}
			const quiet = renderTone(taps, RATE, true);
			expect(Math.max(...quiet.map(Math.abs))).toBeCloseTo(peak / 2, 3);
		});
	}

	it('gives sessions their own pitch, never above the usual one', () => {
		const pitches = Array.from({ length: 40 }, (_, i) => sessionPitch(`session-${i}`));
		expect(Math.max(...pitches)).toBe(1);
		expect(new Set(pitches).size).toBe(4);
		expect(sessionPitch('session-3')).toBe(pitches[3]);
		const low = renderTone(TONES.sent, RATE, false, 0.71).subarray(0, ms(95));
		expect(level(low, 349 * 0.71)).toBeGreaterThan(2 * level(low, 349));
	});

	it('is two taps: rising when sent, low and level when not', () => {
		const sent = renderTone(TONES.sent, RATE);
		const unsent = renderTone(TONES.unsent, RATE);
		const [s1, s2] = [sent.subarray(0, ms(95)), sent.subarray(ms(150), ms(260))];
		expect(level(s1, 349)).toBeGreaterThan(2 * level(s1, 440));
		expect(level(s2, 440)).toBeGreaterThan(2 * level(s2, 349));
		for (const tap of [unsent.subarray(0, ms(95)), unsent.subarray(ms(150), ms(245))]) {
			expect(level(tap, 294)).toBeGreaterThan(1.5 * level(tap, 349));
		}
		const between = Math.max(...unsent.subarray(ms(130), ms(149)).map(Math.abs));
		expect(between).toBeLessThan(Math.max(...unsent.map(Math.abs)) / 4);
	});
});

describe('TonePlayer', () => {
	afterEach(() => vi.unstubAllGlobals());

	it('lets the audio output go when voice ends, but only after the sound being played', () => {
		const sources: { onended?: () => void }[] = [];
		const suspend = vi.fn(async () => {});
		class Ctx {
			sampleRate = RATE;
			destination = {};
			resume = vi.fn(async () => {});
			suspend = suspend;
			createBuffer = () => ({ copyToChannel: () => {} });
			createBufferSource = () => {
				const s: { connect(): void; start(): void; onended?: () => void } = { connect: () => {}, start: () => {} };
				sources.push(s);
				return s;
			};
		}
		vi.stubGlobal('AudioContext', Ctx);
		const p = new TonePlayer();
		p.play('sent');
		expect(sources).toHaveLength(0);
		p.unlock();
		p.play('sent');
		sources[0].onended?.();
		expect(suspend).not.toHaveBeenCalled();
		p.play('unsent');
		p.release();
		expect(suspend).not.toHaveBeenCalled();
		sources[1].onended?.();
		expect(suspend).toHaveBeenCalledTimes(1);
	});
});
