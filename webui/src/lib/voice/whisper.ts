/** Whisper mode: a whisper has no voicing, which is what the detector scores,
 *  so it rarely reaches the detector's defaults even when it is loud. */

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
