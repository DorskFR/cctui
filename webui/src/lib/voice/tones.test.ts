import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { renderTone, TonePlayer, TONES } from './tones';
import { WHISPER_DETECTION } from './whisper';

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

	it('is no voice to the speech detector, even in whisper mode', async () => {
		const ort = await import('onnxruntime-web');
		ort.env.wasm.numThreads = 1;
		ort.env.logLevel = 'error';
		const model = readFileSync('node_modules/@ricky0123/vad-web/dist/silero_vad_v5.onnx');
		const vad = await ort.InferenceSession.create(model);
		const loudest = async (sound: Float32Array) => {
			const heard = new Float32Array(48_000).map((_, i) => (((i * 7919) % 1000) / 1000 - 0.5) * 0.004);
			sound.forEach((v, i) => {
				heard[24_000 + i] += v;
			});
			let state = new ort.Tensor('float32', new Float32Array(256), [2, 1, 128]);
			let most = 0;
			for (let at = 0; at + 512 <= heard.length; at += 512) {
				const out = await vad.run({
					input: new ort.Tensor('float32', heard.slice(at, at + 512), [1, 512]),
					state,
					sr: new ort.Tensor('int64', [16_000n], [])
				});
				state = out.stateN as typeof state;
				if (at >= 23_000) most = Math.max(most, (out.output.data as Float32Array)[0]);
			}
			return most;
		};
		for (const strokes of Object.values(TONES)) {
			expect(await loudest(renderTone(strokes, 16_000))).toBeLessThan(WHISPER_DETECTION.positiveSpeechThreshold);
		}
		// What a voice of that pitch scores: a sound with harmonics.
		const hum = new Float32Array(9600).map((_, i) =>
			[1, 2, 3, 4].reduce((v, n) => v + (0.1 / n) * Math.sin((2 * Math.PI * 220 * n * i) / 16_000), 0)
		);
		expect(await loudest(hum)).toBeGreaterThan(0.3);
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
