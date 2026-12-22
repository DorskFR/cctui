import { afterEach, describe, expect, it, vi } from 'vitest';
import { renderTone, TonePlayer, TONES } from './tones';

const RATE = 48_000;
/** The pitch of a stretch of samples, from how often it crosses zero. */
const pitch = (s: Float32Array) => {
	let up = 0;
	for (let i = 1; i < s.length; i++) if (s[i - 1] < 0 && s[i] >= 0) up++;
	return (up * RATE) / s.length;
};
const cut = (s: Float32Array, fromMs: number, toMs: number) =>
	s.subarray((fromMs * RATE) / 1000, (toMs * RATE) / 1000);

describe('voice tones', () => {
	for (const [name, notes] of Object.entries(TONES)) {
		it(`"${name}" is short and soft, and starts and ends without a click`, () => {
			const s = renderTone(notes, RATE);
			expect(s.length / RATE).toBeLessThan(0.45);
			const peak = Math.max(...s.map(Math.abs));
			expect(peak).toBeGreaterThan(0.05);
			expect(peak).toBeLessThan(0.2);
			const step = Math.max(...s.map((v, i) => Math.abs(v - (s[i - 1] ?? 0))));
			expect(step).toBeLessThan(0.03);
			expect(Math.abs(s[0])).toBeLessThan(0.001);
			expect(Math.abs(s.at(-1) ?? 1)).toBeLessThan(0.001);
		});
	}

	it('rises when sent, falls when not, and stays above the pitch of a voice', () => {
		const sent = renderTone(TONES.sent, RATE);
		const unsent = renderTone(TONES.unsent, RATE);
		const [s1, s2] = [pitch(cut(sent, 5, 75)), pitch(cut(sent, 120, 250))];
		const [u1, u2] = [pitch(cut(unsent, 5, 125)), pitch(cut(unsent, 170, 370))];
		expect(s2).toBeGreaterThan(s1 * 1.2);
		expect(u2).toBeLessThan(u1 * 0.85);
		for (const n of Object.values(TONES).flat()) expect(Math.min(n.from, n.to)).toBeGreaterThan(500);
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
