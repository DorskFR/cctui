import { afterEach, describe, expect, it, vi } from 'vitest';
import { renderTone, TonePlayer, TONES } from './tones';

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
	for (const [name, strokes] of Object.entries(TONES)) {
		it(`"${name}" is short, low and soft, and starts and ends without a click`, () => {
			const s = renderTone(strokes, RATE);
			expect(s.length).toBeLessThanOrEqual(ms(600));
			const after = Math.max(...s.subarray(ms(500)).map(Math.abs));
			const peak = Math.max(...s.map(Math.abs));
			expect(after).toBeLessThan(peak / 8);
			expect(peak).toBeGreaterThan(0.05);
			expect(peak).toBeLessThan(0.2);
			const step = Math.max(...s.map((v, i) => Math.abs(v - (s[i - 1] ?? 0))));
			expect(step).toBeLessThan(0.02);
			expect(Math.abs(s[0])).toBeLessThan(0.001);
			expect(Math.abs(s.at(-1) ?? 1)).toBeLessThan(0.001);
			for (const { hz } of strokes) {
				expect(hz).toBeGreaterThanOrEqual(200);
				expect(hz).toBeLessThanOrEqual(450);
			}
			const quiet = renderTone(strokes, RATE, true);
			expect(Math.max(...quiet.map(Math.abs))).toBeCloseTo(peak / 2, 3);
		});
	}

	it('rises when sent, falls when not', () => {
		const sent = renderTone(TONES.sent, RATE);
		const unsent = renderTone(TONES.unsent, RATE);
		const start = (s: Float32Array) => s.subarray(0, ms(110));
		const end = (s: Float32Array) => s.subarray(ms(250), ms(500));
		expect(level(start(sent), 330)).toBeGreaterThan(3 * level(start(sent), 440));
		expect(level(end(sent), 440)).toBeGreaterThan(2 * level(end(sent), 330));
		expect(level(start(unsent), 392)).toBeGreaterThan(3 * level(start(unsent), 294));
		expect(level(end(unsent), 294)).toBeGreaterThan(2 * level(end(unsent), 392));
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
