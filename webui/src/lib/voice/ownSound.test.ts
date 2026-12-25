import { describe, expect, it } from 'vitest';
import { OwnSound } from './ownSound';
import { rms } from './pcm';
import { renderTone, TONE_HZ, TONES, type VoiceTone } from './tones';

const RATE = 16_000;
const FRAME = 512;
const HISS = 0.004;

const room = (n: number) => new Float32Array(n).map((_, i) => (((i * 7919) % 1009) / 1009 - 0.5) * HISS);

/** A vowel: harmonics of a pitch that moves, as a voice's does. */
const vowel = (ms: number, level: number) => {
	let phase = 0;
	return new Float32Array((ms * RATE) / 1000).map((_, i) => {
		phase += (2 * Math.PI * (170 + 40 * Math.sin(i / 1500))) / RATE;
		return level * [1, 2, 3, 4, 5, 6].reduce((v, n) => v + Math.sin(n * phase) / n, 0);
	});
};

/** Frames that hold more than the sound, out of a second from its start. */
function someone(tone: VoiceTone, echo: number, lateMs: number, voice?: Float32Array, voiceAtMs = 0) {
	const heard = room(RATE * 1.5);
	const put = (s: Float32Array, atMs: number, gain: number) =>
		s.forEach((v, i) => {
			heard[Math.round((atMs * RATE) / 1000) + i] += v * gain;
		});
	put(renderTone(TONES[tone], RATE), 100 + lateMs, echo);
	if (voice) put(voice, 100 + voiceAtMs, 1);
	const own = new OwnSound(TONE_HZ[tone], FRAME, RATE);
	let n = 0;
	for (let at = 0; at + FRAME <= RATE; at += FRAME) {
		if (own.someoneElse(heard.slice(at, at + FRAME), rms(room(FRAME)))) n++;
	}
	return n;
}

describe('OwnSound', () => {
	for (const tone of ['sent', 'unsent'] as const) {
		it(`finds nobody in "${tone}" alone, at any level and lag`, () => {
			for (const echo of [1.5, 1, 0.3, 0.05]) {
				for (const lateMs of [0, 7, 13, 21, 200]) expect(someone(tone, echo, lateMs)).toBeLessThan(3);
			}
		});

		it(`finds a voice over "${tone}", also a short one much softer than it`, () => {
			for (const [ms, level] of [[500, 0.1], [300, 0.05], [500, 0.01]]) {
				expect(someone(tone, 1, 0, vowel(ms, level), 80)).toBeGreaterThanOrEqual(5);
			}
		});
	}
});
