/** Push-to-talk dictation: record the microphone while held, transcribe
 *  the clip through `/voice/transcribe`. */
import { api } from '#lib/api.ts';
import type { VoiceTranscript } from '@bindings/VoiceTranscript';
import { echo } from './echo.svelte.ts';
import { dictates } from './playback';
import { wakeSpeech } from './wakeSpeech';
import { WHISPER_RMS } from './whisper';

const PREFERRED = ['audio/webm;codecs=opus', 'audio/webm', 'audio/mp4', 'audio/ogg;codecs=opus'];

export function pickMime(supported: (t: string) => boolean): string | undefined {
	return PREFERRED.find(supported);
}

export async function transcribeBlob(blob: Blob, language?: string, signal?: AbortSignal): Promise<string> {
	const form = new FormData();
	form.append('file', blob, blob.type === 'audio/wav' ? 'clip.wav' : 'clip.webm');
	if (language) form.append('language', language);
	const res = await api.postForm<VoiceTranscript>('/voice/transcribe', form, { signal });
	return res.text.trim();
}

export const SPEECH_RMS = 0.02;
const METER_TICK_MS = 50;
/** Voiced ticks needed to count as speech, so a click's thump does not. */
const SPEECH_TICKS = 4;

export function rms(frame: Float32Array): number {
	let sum = 0;
	for (const v of frame) sum += v * v;
	return frame.length ? Math.sqrt(sum / frame.length) : 0;
}

/** How long a meter context that did not start in the tap may take to run
 *  before the clip records unmetered. */
export const METER_RESUME_MS = 250;

interface Meter {
	ctx: AudioContext;
	timer: ReturnType<typeof setInterval>;
}

export class Dictation {
	private recorder: MediaRecorder | null = null;
	private meter: Meter | null = null;
	private pending: AudioContext | null = null;
	private unmetered = false;
	private live = false;
	private voicedTicks = 0;
	private whisperedTicks = 0;
	private chunks: Blob[] = [];
	private stream: MediaStream | null = null;
	private wanted = false;
	/** The latest start: a microphone that opens for an earlier one is closed. */
	private run = 0;
	private lastLevel = 0;
	private readonly device: () => { micId?: string; language?: string };
	private readonly onlevel?: (level: number) => void;
	private readonly onlive?: () => void;

	/** `onlive` fires once per recording, when audio is known to flow: the first
	 *  non-zero meter frame, or the recorder starting where the level cannot be read. */
	constructor(
		device: () => { micId?: string; language?: string } = () => ({}),
		onlevel?: (level: number) => void,
		onlive?: () => void
	) {
		this.device = device;
		this.onlevel = onlevel;
		this.onlive = onlive;
	}

	get recording(): boolean {
		return this.recorder?.state === 'recording';
	}

	/** The input RMS of the last meter tick; null where the level cannot be read. */
	get level(): number | null {
		if (this.unmetered || !this.meter || this.meter.ctx.state !== 'running') return null;
		return this.lastLevel;
	}

	/** Whether a voice was heard; always true where the level cannot be read. */
	get heard(): boolean {
		return this.unread || this.voicedTicks >= SPEECH_TICKS;
	}

	/** `heard`, for a voice as quiet as a whisper. */
	get heardWhisper(): boolean {
		return this.unread || this.whisperedTicks >= SPEECH_TICKS;
	}

	private get unread(): boolean {
		return this.unmetered || (!!this.meter && this.meter.ctx.state !== 'running');
	}

	/** Call inside the user gesture: the meter context is created and resumed
	 *  before the first await, or some browsers keep it suspended.
	 *  A `stop` or `cancel` before the microphone opens wins: it never records. */
	async start() {
		if (this.recorder || this.wanted) return;
		this.wanted = true;
		const run = ++this.run;
		dictates(this, true);
		this.voicedTicks = 0;
		this.whisperedTicks = 0;
		this.lastLevel = 0;
		this.unmetered = false;
		this.live = false;
		const meter = this.openMeter();
		let stream: MediaStream;
		try {
			stream = await echo.open(this.device().micId);
		} catch (e) {
			if (run !== this.run) return;
			this.wanted = false;
			dictates(this, false);
			this.closeMeter();
			throw e;
		}
		if (!this.wanted || run !== this.run) {
			for (const t of stream.getTracks()) t.stop();
			if (run !== this.run) return;
			dictates(this, false);
			this.closeMeter();
			return;
		}
		wakeSpeech((clip) => transcribeBlob(clip));
		this.stream = stream;
		const mimeType = pickMime((t) => MediaRecorder.isTypeSupported(t));
		this.recorder = new MediaRecorder(this.stream, mimeType ? { mimeType } : undefined);
		this.chunks = [];
		this.recorder.ondataavailable = (e) => {
			if (e.data.size) this.chunks.push(e.data);
		};
		this.recorder.start();
		if (!meter) this.goUnmetered();
		else if (meter.ctx.state === 'running') this.listen(meter.ctx, stream);
		else void this.awaitMeter(meter, stream);
	}

	private openMeter(): { ctx: AudioContext; resumed: Promise<void> } | null {
		const Ctx = globalThis.AudioContext;
		if (typeof Ctx !== 'function') return null;
		try {
			const ctx = new Ctx();
			this.pending = ctx;
			return { ctx, resumed: ctx.resume().catch(() => {}) };
		} catch {
			return null;
		}
	}

	/** A media stream source on a suspended context makes the recorder on the
	 *  same stream record silence: never connect one that is not running. */
	private async awaitMeter(meter: { ctx: AudioContext; resumed: Promise<void> }, stream: MediaStream) {
		let timer: ReturnType<typeof setTimeout> | undefined;
		await Promise.race([meter.resumed, new Promise<void>((r) => (timer = setTimeout(r, METER_RESUME_MS)))]);
		clearTimeout(timer);
		if (this.pending !== meter.ctx || this.stream !== stream) return;
		if (meter.ctx.state === 'running') this.listen(meter.ctx, stream);
		else this.goUnmetered();
	}

	private goUnmetered() {
		this.closeMeter();
		this.unmetered = true;
		this.markLive();
	}

	private closeMeter() {
		const ctx = this.pending;
		this.pending = null;
		if (ctx) void ctx.close().catch(() => {});
	}

	private markLive() {
		if (this.live) return;
		this.live = true;
		this.onlive?.();
	}

	private listen(ctx: AudioContext, stream: MediaStream) {
		this.pending = null;
		try {
			const analyser = ctx.createAnalyser();
			analyser.fftSize = 1024;
			ctx.createMediaStreamSource(stream).connect(analyser);
			const frame = new Float32Array(analyser.fftSize);
			const timer = setInterval(() => {
				analyser.getFloatTimeDomainData(frame);
				this.lastLevel = rms(frame);
				if (this.lastLevel >= SPEECH_RMS) this.voicedTicks += 1;
				if (this.lastLevel >= WHISPER_RMS) this.whisperedTicks += 1;
				if (this.lastLevel > 0) this.markLive();
				this.onlevel?.(this.lastLevel);
			}, METER_TICK_MS);
			this.meter = { ctx, timer };
		} catch {
			void ctx.close().catch(() => {});
			this.unmetered = true;
			this.markLive();
		}
	}

	/** The transcript of what was recorded, empty when nothing was heard.
	 *  Settles even when the recorder already stopped on its own (mic taken away). */
	async stop(signal?: AbortSignal): Promise<string> {
		const rec = this.recorder;
		this.wanted = false;
		if (!rec) return '';
		this.recorder = null;
		const clip = await new Promise<Blob>((resolve) => {
			const done = () => resolve(new Blob(this.chunks, { type: rec.mimeType }));
			if (rec.state === 'inactive') return done();
			rec.onstop = done;
			signal?.addEventListener('abort', done, { once: true });
			rec.stop();
		});
		this.release();
		if (!clip.size || signal?.aborted) return '';
		return transcribeBlob(clip, this.device().language, signal);
	}

	cancel() {
		this.wanted = false;
		const rec = this.recorder;
		this.recorder = null;
		if (rec && rec.state !== 'inactive') rec.stop();
		this.release();
	}

	private release() {
		dictates(this, false);
		this.closeMeter();
		if (this.meter) {
			clearInterval(this.meter.timer);
			void this.meter.ctx.close().catch(() => {});
			this.meter = null;
		}
		for (const t of this.stream?.getTracks() ?? []) t.stop();
		this.stream = null;
		this.chunks = [];
	}
}
