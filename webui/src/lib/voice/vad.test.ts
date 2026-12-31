import type { RealTimeVADOptions } from '@ricky0123/vad-web';
import {
	defaultFrameProcessorOptions,
	FrameProcessor
} from '@ricky0123/vad-web/dist/frame-processor.js';
import { Message } from '@ricky0123/vad-web/dist/messages.js';
import { describe, expect, it, vi } from 'vitest';
import { DEFAULT_VOICE } from '#lib/settings.svelte.ts';
import { closes, configureOrt, createVad, oneAtATime, type OrtEnvLike, restInSilence, SILENT_RMS, vadTiming } from './vad';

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

/** Scores a frame as Silero does, beside the loudest it remembers. */
const { mics, detector } = vi.hoisted(() => {
	let loudest = 0;
	return {
		mics: { live: 0 },
		detector: {
			hear: async (_: Float32Array): Promise<void> => {},
			process: async (frame: Float32Array) => {
				loudest = Math.max(loudest, frame[0]);
				const isSpeech = frame[0] > 0.001 && frame[0] >= loudest * 0.2 ? 0.9 : 0.02;
				return { isSpeech, notSpeech: 1 - isSpeech };
			},
			reset_state: () => {
				loudest = 0;
			}
		}
	};
});
vi.mock('@ricky0123/vad-web', () => ({
	MicVAD: {
		/** Like the library's, it opens the microphone when made unless told not to. */
		new: async (opts: Partial<RealTimeVADOptions>) => {
			const frames = new FrameProcessor(
				detector.process,
				detector.reset_state,
				{ ...defaultFrameProcessorOptions, ...opts },
				32
			);
			frames.resume();
			detector.hear = (frame) =>
				frames.process(frame, (e) => {
					if (e.msg === Message.SpeechEnd) void opts.onSpeechEnd?.(e.audio);
					if (e.msg === Message.VADMisfire) void opts.onVADMisfire?.();
				});
			let on = false;
			const set = async (to: boolean) => {
				if (on !== to) mics.live += to ? 1 : -1;
				on = to;
			};
			if (opts.startOnLoad !== false) await set(true);
			return {
				model: detector,
				start: () => set(true),
				pause: () => set(false),
				destroy: () => set(false)
			};
		}
	}
}));

describe('a soft answer after something loud', () => {
	it.each([
		['a sentence', 1000, ['end', 'end']],
		['a noise too short to be one', 200, ['misfire', 'end']]
	])('is heard after %s', async (_, loudMs, heard) => {
		detector.reset_state();
		const got: string[] = [];
		const cb = {
			onSpeechStart() {},
			onSpeechEnd: () => got.push('end'),
			onMisfire: () => got.push('misfire'),
			onFrame() {}
		};
		await createVad(cb, { endOfTurnMs: 1500 });
		for (const [level, ms] of [
			[0.1, loudMs],
			[0, 2000],
			[0.01, 700],
			[0, 2000]
		]) {
			for (let i = 0; i < ms / 32; i++) await detector.hear(new Float32Array(512).fill(level));
		}
		expect(got).toEqual(heard);
	});
});

describe('a detector that rests in silence', () => {
	const frame = (n: number, level: number) => Object.assign(new Float32Array(512).fill(level), { n });
	const setup = () => {
		const heard: number[] = [];
		const judge = restInSilence(async (f) => {
			await new Promise((r) => setTimeout(r, Math.random()));
			heard.push((f as ReturnType<typeof frame>).n);
			return { isSpeech: 0.9, notSpeech: 0.1 };
		});
		return { heard, judge };
	};

	it('stops judging, then hears what came just before the first sound, in order', async () => {
		const { heard, judge } = setup();
		const silence = await Promise.all(Array.from({ length: 100 }, (_, n) => judge(frame(n, 0))));
		expect(heard.length).toBeLessThan(20);
		expect(silence.at(-1)?.isSpeech).toBe(0);
		heard.length = 0;
		const [first] = await Promise.all([judge(frame(100, 0.01)), judge(frame(101, 0.01))]);
		expect(first.isSpeech).toBe(0.9);
		expect(heard).toEqual([92, 93, 94, 95, 96, 97, 98, 99, 100, 101]);
	});

	it('never rests on a sound, however soft, nor in a pause between words', async () => {
		const { heard, judge } = setup();
		for (let n = 0; n < 60; n++) await judge(frame(n, n % 20 < 10 ? SILENT_RMS * 1.1 : 0));
		expect(heard).toHaveLength(60);
	});
});

describe('opening and closing the microphone', () => {
	it('stays closed until asked, so voice that starts muted never opens it', async () => {
		const cb = { onSpeechStart() {}, onSpeechEnd() {}, onMisfire() {}, onFrame() {} };
		const vad = await createVad(cb, { endOfTurnMs: 2000 });
		expect(mics.live).toBe(0);
		vad.pause();
		expect(mics.live).toBe(0);
		await vad.start();
		expect(mics.live).toBe(1);
		vad.pause();
		await vi.waitFor(() => expect(mics.live).toBe(0));
	});

	/** A microphone that takes a while to open; closing it before then does nothing. */
	function slow() {
		const mic = {
			open: 0,
			opened: 0,
			gone: false,
			start: vi.fn(async () => {
				await new Promise((r) => setTimeout(r, 400));
				mic.open++;
				mic.opened++;
			}),
			pause: vi.fn(async () => {
				if (mic.open) mic.open--;
			}),
			destroy: vi.fn(async () => {
				if (mic.open) mic.open--;
				mic.gone = true;
			})
		};
		return mic;
	}

	it('leaves it as last asked, however quick the taps', async () => {
		vi.useFakeTimers();
		const mic = slow();
		const vad = oneAtATime(mic);
		void vad.start();
		await vi.advanceTimersByTimeAsync(500);
		for (const tap of ['pause', 'start', 'pause'] as const) {
			void vad[tap]();
			await vi.advanceTimersByTimeAsync(200);
		}
		await vi.advanceTimersByTimeAsync(2000);
		expect(mic.open).toBe(0);
		void vad.start();
		await vi.advanceTimersByTimeAsync(500);
		expect(mic.open).toBe(1);
		vi.useRealTimers();
	});

	it('closes one that was still opening when voice ended, and never opens it again', async () => {
		vi.useFakeTimers();
		const mic = slow();
		const vad = oneAtATime(mic);
		void vad.start();
		await vi.advanceTimersByTimeAsync(100);
		vad.destroy();
		void vad.start();
		await vi.advanceTimersByTimeAsync(2000);
		expect(mic).toMatchObject({ open: 0, opened: 1, gone: true });
		vi.useRealTimers();
	});

	it('closes an open one at once, and reports one that will not open', async () => {
		const mic = slow();
		const vad = oneAtATime({ ...mic, start: async () => {} });
		await vad.start();
		vad.pause();
		expect(mic.pause).toHaveBeenCalledTimes(1);
		const denied = oneAtATime({ ...mic, start: () => Promise.reject(new Error('denied')) });
		await expect(denied.start()).rejects.toThrow('denied');
	});
});

it('closes the microphone though the library broke off its start and can close nothing', async () => {
	const track = { stop: vi.fn() };
	const close = vi.fn(async () => {});
	const broken = {
		start: async () => {},
		pause: async () => {},
		destroy: async () => {
			throw new Error('MicVAD has null stream, audio context, or processor adapter');
		}
	};
	const inside = { _audioContext: { state: 'running', close } as unknown as AudioContext };
	const vad = oneAtATime(closes(broken, inside, () => ({ getTracks: () => [track] }) as unknown as MediaStream));
	await vad.destroy();
	expect(track.stop).toHaveBeenCalledOnce();
	expect(close).toHaveBeenCalledOnce();
});
