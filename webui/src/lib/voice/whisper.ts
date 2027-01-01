/** Whisper mode: a whisper has no voicing, which is what the detector scores,
 *  so it rarely reaches the detector's defaults even when it is loud. */

/** Speech models that write nothing for a noise. Whisper writes "Thank you."
 *  for most, so with any other only what is likely someone may be sent. */
export const silentOnNoise = (model: string): boolean => /parakeet/i.test(model);

/** Options `MicVAD` takes in place of its defaults (0.3, 0.25, 400 ms). */
export const WHISPER_DETECTION = {
	positiveSpeechThreshold: 0.15,
	negativeSpeechThreshold: 0.1,
	minSpeechMs: 200
} as const;

/** Input level that counts as a voice when a dictation hold is released. */
export const WHISPER_RMS = 0.004;

/** Audio kept from before the detector fires: it often misses the first words. */
export const WHISPER_PRE_ROLL_MS = 3_000;

/** Longest an utterance goes on by level alone after the detector ended it. */
export const TRAIL_MAX_MS = 15_000;

const ROOM_WINDOW_MS = 6_000;
const RECENT_MS = 1_500;
const OVER_ROOM = 2;
const LOUD_FRAMES = 3;

/** Whether someone still seems to talk, by level: the detector often scores
 *  the end of a whispered sentence as silence. The room is the quiet fifth of
 *  the last seconds, so a noise that stays becomes the room. */
export class RoomLevel {
	private levels: number[] = [];
	private readonly window: number;
	private readonly recent: number;

	constructor(frameMs: number) {
		this.window = Math.round(ROOM_WINDOW_MS / frameMs);
		this.recent = Math.round(RECENT_MS / frameMs);
	}

	frame(level: number) {
		this.levels.push(level);
		if (this.levels.length > this.window) this.levels.shift();
	}

	get talking(): boolean {
		const sorted = [...this.levels].sort((a, b) => a - b);
		const room = sorted[Math.floor(sorted.length / 5)] ?? 0;
		return this.levels.slice(-this.recent).filter((l) => l > room * OVER_ROOM).length >= LOUD_FRAMES;
	}

	clear() {
		this.levels = [];
	}
}

/** What a whisper is made of, a hiss with little below it, in three bands (Hz). */
const BANDS = [
	[1000, 2000],
	[2000, 4000],
	[4000, 7000]
] as const;
/** A quiet beep is in one band; a whisper is in two at once. */
const BANDS_AT_ONCE = 2;
const HISS_ROOM_MS = 10_000;
const HISS_ROOM_SHARE = 0.1;
/** Heard before anything can be told from the room. */
const HISS_LEARN_MS = 1_000;
const HISS_OVER_ROOM = 2;
/** A microphone that sends digital silence would make any sound loud. */
const HISS_FLOOR = 5e-5;
/** This much of a second over the room is someone, not a click. */
const HISS_START_MS = 192;
const HISS_LAST_MS = 100;
/** Scores far under `WHISPER_DETECTION` still tell a whisper from a noise, once
 *  several of a second have them. */
const LIKELY_PROB = 0.05;
const LIKELY_MS = 128;

/** Second-order band-pass, 0 dB at its centre. */
class BandPass {
	private readonly b: number;
	private readonly a1: number;
	private readonly a2: number;
	private x1 = 0;
	private x2 = 0;
	private y1 = 0;
	private y2 = 0;

	constructor(low: number, high: number, sampleRate: number) {
		const w = (2 * Math.PI * Math.sqrt(low * high)) / sampleRate;
		const alpha = (Math.sin(w) * (high - low)) / (2 * Math.sqrt(low * high));
		this.b = alpha / (1 + alpha);
		this.a1 = (-2 * Math.cos(w)) / (1 + alpha);
		this.a2 = (1 - alpha) / (1 + alpha);
	}

	step(x: number): number {
		const y = this.b * (x - this.x2) - this.a1 * this.y1 - this.a2 * this.y2;
		this.x2 = this.x1;
		this.x1 = x;
		this.y2 = this.y1;
		this.y1 = y;
		return y;
	}
}

/** Hears a whisper by its level over the room, where the detector scores none:
 *  in the bands a whisper is in, so neither a door nor a fan counts. A noise
 *  that stays becomes the room. */
export class Hiss {
	private readonly filters: BandPass[][];
	private readonly levels: number[][] = BANDS.map(() => []);
	private over: boolean[] = [];
	private scored: boolean[] = [];
	private readonly frames: (ms: number) => number;

	constructor(frameMs: number, sampleRate: number) {
		this.frames = (ms) => Math.round(ms / frameMs);
		this.filters = BANDS.map(([low, high]) => [0, 1].map(() => new BandPass(low, high, sampleRate)));
	}

	frame(samples: Float32Array, speechProb: number) {
		let bands = 0;
		this.filters.forEach(([first, second], i) => {
			let sum = 0;
			for (const s of samples) sum += second.step(first.step(s)) ** 2;
			const level = Math.sqrt(sum / samples.length);
			const levels = this.levels[i];
			levels.push(level);
			if (levels.length > this.frames(HISS_ROOM_MS)) levels.shift();
			const room = [...levels].sort((a, b) => a - b)[Math.floor(levels.length * HISS_ROOM_SHARE)];
			if (level > Math.max(room, HISS_FLOOR) * HISS_OVER_ROOM) bands++;
		});
		const learnt = this.levels[0].length > this.frames(HISS_LEARN_MS);
		this.over.push(learnt && bands >= BANDS_AT_ONCE);
		this.scored.push(speechProb >= LIKELY_PROB);
		if (this.over.length > this.frames(HISS_ROOM_MS)) {
			this.over.shift();
			this.scored.shift();
		}
	}

	/** Someone began to whisper within the last second. */
	get starts(): boolean {
		return this.within(this.over, 1000) >= this.frames(HISS_START_MS);
	}

	/** Something was still heard in the last `ms`. */
	heard(ms: number): boolean {
		return this.within(this.over, ms) >= this.frames(HISS_LAST_MS);
	}

	/** What is heard is likely someone, not a noise. */
	get likely(): boolean {
		return this.within(this.scored, 1000) >= this.frames(LIKELY_MS);
	}

	private within(marks: boolean[], ms: number): number {
		return marks.slice(-this.frames(ms)).filter(Boolean).length;
	}
}
