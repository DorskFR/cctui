import {
	defaultFrameProcessorOptions,
	FrameProcessor
} from '@ricky0123/vad-web/dist/frame-processor.js';
import { Message } from '@ricky0123/vad-web/dist/messages.js';
import { describe, expect, it } from 'vitest';
import { DEFAULT_VOICE } from '#lib/settings.svelte.ts';
import { configureOrt, type OrtEnvLike, vadTiming } from './vad';

describe('configureOrt', () => {
	it('pins a single wasm thread when the page is not cross-origin isolated', () => {
		const env: OrtEnvLike = { wasm: {} };
		configureOrt(env, false);
		expect(env.wasm.numThreads).toBe(1);
		expect(env.logLevel).toBe('error');
	});

	it('leaves the thread count to onnxruntime when isolated', () => {
		const env: OrtEnvLike = { wasm: {} };
		configureOrt(env, true);
		expect(env.wasm.numThreads).toBeUndefined();
		expect(env.logLevel).toBe('error');
	});
});

describe('end of turn', () => {
	/** `model: 'v5'` hands the VAD 512-sample frames at 16 kHz. */
	const MS_PER_FRAME = 32;

	async function utterances(
		redemption: Partial<typeof defaultFrameProcessorOptions>,
		script: [number, number][]
	) {
		let prob = 0;
		const vad = new FrameProcessor(
			async () => ({ isSpeech: prob, notSpeech: 1 - prob }),
			() => {},
			{ ...defaultFrameProcessorOptions, ...redemption },
			MS_PER_FRAME
		);
		vad.resume();
		let ends = 0;
		for (const [p, ms] of script) {
			prob = p;
			for (let i = 0; i < ms / MS_PER_FRAME; i++) {
				await vad.process(new Float32Array(512), (e) => {
					if (e.msg === Message.SpeechEnd) ends++;
				});
			}
		}
		return ends;
	}

	const SPEECH = 0.9;
	const SILENCE = 0.05;
	const hesitation: [number, number][] = [
		[SPEECH, 1000],
		[SILENCE, 1900],
		[SPEECH, 1000],
		[SILENCE, 5000]
	];

	it('keeps a sentence with a thinking pause as one utterance by default', async () => {
		const timing = vadTiming({ endOfTurnMs: DEFAULT_VOICE.endOfTurnMs });
		expect(await utterances(timing, hesitation)).toBe(1);
	});

	it("splits it on the library's own 1.4 s default", async () => {
		expect(defaultFrameProcessorOptions.redemptionMs).toBe(1400);
		expect(await utterances({}, hesitation)).toBe(2);
	});

	it('ends the turn once the chosen pause has passed', async () => {
		const timing = vadTiming({ endOfTurnMs: 1500 });
		expect(await utterances(timing, hesitation)).toBe(2);
	});

	/** Detector scores of a loud, clear whisper: mostly silence to it, short peaks under 0.3. */
	const whispered: [number, number][] = [
		[0.02, 500],
		[0.2, 128],
		[0.06, 320],
		[0.22, 128],
		[0.04, 320],
		[0.18, 64],
		[0.02, 5000]
	];

	it('hears a whisper in whisper mode only', async () => {
		const timing = { endOfTurnMs: DEFAULT_VOICE.endOfTurnMs };
		expect(await utterances(vadTiming(timing), whispered)).toBe(0);
		expect(await utterances(vadTiming({ ...timing, whisper: true }), whispered)).toBe(1);
	});

	it('overrides nothing but the end of turn with whisper mode off', () => {
		expect(vadTiming({ endOfTurnMs: 2000, whisper: false })).toEqual({ redemptionMs: 2000 });
	});
});
