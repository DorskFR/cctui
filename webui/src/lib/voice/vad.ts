/** Browser voice-activity detection on top of `@ricky0123/vad-web` (Silero),
 *  loaded on first use so pages that never go live pay nothing. The model
 *  and the onnxruntime wasm are served from `/vad/`, copied out of
 *  node_modules by `scripts/copy-vad-assets.mjs`. */

import { echo } from './echo.svelte.ts';
import { rms } from './pcm';
import { WHISPER_DETECTION } from './whisper';

export interface VadCallbacks {
	onSpeechStart(): void;
	onSpeechEnd(): void;
	/** Speech too short to be an utterance; its frames are to be dropped. */
	onMisfire(): void;
	/** Every 16 kHz mono frame, speaking or not, with its speech probability. */
	onFrame(frame: Float32Array, speechProb: number): void;
	/** The microphone went away by itself: unplugged, or taken. */
	onLost?(): void;
}

export interface VadHandle {
	start(): Promise<void> | void;
	pause(): void;
	/** Settles once the microphone is closed, where that takes a while. */
	destroy(): Promise<void> | void;
}

export interface VadOptions {
	/** Silence, in ms, that ends an utterance. */
	endOfTurnMs: number;
	whisper?: boolean;
}

export type VadFactory = (cb: VadCallbacks, opts: VadOptions) => Promise<VadHandle>;

/** What `MicVAD` takes from `VadOptions`. Its own `redemptionMs` default,
 *  1.4 s, ends a turn on an ordinary thinking pause. */
export const vadTiming = (opts: VadOptions) => ({
	redemptionMs: opts.endOfTurnMs,
	...(opts.whisper ? WHISPER_DETECTION : {})
});

export const VAD_ASSET_PATH = '/vad/';

export interface OrtEnvLike {
	logLevel?: string;
	wasm: { numThreads?: number };
}

/** onnxruntime-web ships only the threaded wasm build; its threads need
 *  SharedArrayBuffer, which a page without cross-origin isolation lacks. */
export function configureOrt(env: OrtEnvLike, isolated: boolean): void {
	env.logLevel = 'error';
	if (!isolated) env.wasm.numThreads = 1;
}

interface Mic {
	start(): Promise<void>;
	pause(): Promise<void>;
	destroy(): Promise<void>;
}

/** Opening a microphone takes a while, and closing it before it is open closes
 *  nothing: each change waits for the one under way, and only the last counts. */
export function oneAtATime(mic: Mic): VadHandle {
	const steps = { on: () => mic.start(), off: () => mic.pause(), gone: () => mic.destroy() };
	let is: keyof typeof steps = 'off';
	let want: keyof typeof steps = 'off';
	let busy: Promise<void> | null = null;
	const change = async () => {
		try {
			while (is !== want) {
				const to: typeof want = want;
				await steps[to]();
				is = to;
			}
		} finally {
			busy = null;
		}
	};
	const go = async (to: typeof want) => {
		if (want === 'gone') return;
		want = to;
		if (!busy && is !== want) busy = change();
		await busy;
	};
	return {
		start: () => go('on'),
		pause: () => void go('off').catch(() => {}),
		destroy: () => go('gone').catch(() => {})
	};
}

interface Score {
	isSpeech: number;
	notSpeech: number;
}
type Judge = (frame: Float32Array) => Promise<Score>;

/** Below any voice, the softest word across a room included (-60 dBFS). */
export const SILENT_RMS = 0.001;
/** Frames of silence the detector still hears before it rests. */
const REST_AFTER = 16;
/** Frames from before a sound that it then hears first: it judges a frame beside what came before. */
const CATCH_UP = 8;

/** The detector is what an open microphone costs, so it rests while nothing sounds. */
export function restInSilence(judge: Judge): Judge {
	const missed: Float32Array[] = [];
	let silent = 0;
	let turn: Promise<unknown> = Promise.resolve();
	const hear = async (frame: Float32Array): Promise<Score> => {
		silent = rms(frame) < SILENT_RMS ? silent + 1 : 0;
		if (silent > REST_AFTER) {
			missed.push(frame);
			if (missed.length > CATCH_UP) missed.shift();
			return { isSpeech: 0, notSpeech: 1 };
		}
		for (const before of missed.splice(0)) await judge(before);
		return judge(frame);
	};
	return (frame) => {
		const score = turn.then(() => hear(frame));
		turn = score.catch(() => {});
		return score;
	};
}

/** What the library keeps to itself. */
interface Inside {
	model: { reset_state(): void };
	frameProcessor?: { modelProcessFunc: Judge };
	_audioContext?: AudioContext | null;
}

/** The library leaves its sound engine running while paused. A phone may refuse to start one
 *  again without a tap, so there it stays. */
function restsWhenPaused(vad: Mic, inside: Inside): Mic {
	const wake = () => void inside._audioContext?.resume().catch(() => {});
	return {
		start: async () => {
			wake();
			await vad.start();
			wake();
		},
		pause: async () => {
			await vad.pause();
			const engine = inside._audioContext;
			if (engine && !matchMedia('(pointer: coarse)').matches) await engine.suspend().catch(() => {});
		},
		destroy: () => vad.destroy()
	};
}

/** Once the library failed halfway through a start, it closes nothing any more. */
export const closes = (vad: Mic, inside: Pick<Inside, '_audioContext'>, stream: () => MediaStream | undefined): Mic => ({
	start: () => vad.start(),
	pause: () => vad.pause(),
	destroy: async () => {
		try {
			await vad.destroy();
		} finally {
			for (const track of stream()?.getTracks() ?? []) track.stop();
			const engine = inside._audioContext;
			if (engine && engine.state !== 'closed') await engine.close().catch(() => {});
		}
	}
});

/** Silero judges a frame beside what it heard before: after loud speech a soft
 *  answer scores as silence, for many seconds. The library forgets only when
 *  paused, and offers no other way. */
const forget = (vad: object) => (vad as Inside).model.reset_state();

export const createVad = async (
	cb: VadCallbacks,
	opts: VadOptions,
	micId?: string
): Promise<VadHandle> => {
	const { MicVAD } = await import('@ricky0123/vad-web');
	let stream: MediaStream | undefined;
	const open = async () => {
		stream = await echo.open(micId, opts.whisper);
		for (const track of stream.getTracks()) track.addEventListener('ended', () => cb.onLost?.());
		return stream;
	};
	const vad = await MicVAD.new({
		getStream: open,
		resumeStream: open,
		startOnLoad: false,
		model: 'v5',
		...vadTiming(opts),
		baseAssetPath: VAD_ASSET_PATH,
		onnxWASMBasePath: VAD_ASSET_PATH,
		ortConfig: (ort) => configureOrt(ort.env, globalThis.crossOriginIsolated === true),
		onSpeechStart: () => cb.onSpeechStart(),
		onSpeechEnd: () => {
			forget(vad);
			cb.onSpeechEnd();
		},
		onVADMisfire: () => {
			forget(vad);
			cb.onMisfire();
		},
		onFrameProcessed: (probs: { isSpeech: number }, frame: Float32Array) =>
			cb.onFrame(frame, probs.isSpeech)
	});
	const inside = vad as unknown as Inside;
	// A whisper can be as quiet as the room.
	if (!opts.whisper && inside.frameProcessor)
		inside.frameProcessor.modelProcessFunc = restInSilence(inside.frameProcessor.modelProcessFunc);
	return oneAtATime(restsWhenPaused(closes(vad, inside, () => stream), inside));
};
