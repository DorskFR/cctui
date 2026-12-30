/** A pause this long ends a piece of speech. */
export const PIECE_PAUSE_MS = 500;
/** Longer than any command. */
export const PIECE_MAX_MS = 3000;
const PIECE_MIN_MS = 100;
/** Kept from before the detector is sure: a first consonant. */
const LEAD_MS = 400;
const TRAIL_MS = 200;

/** Cuts what the microphone hears into pieces of speech with a pause after them,
 *  and keeps only the short ones: such a piece may be a spoken command. */
export class ShortSpeech {
	private frames: Float32Array[] = [];
	private length = 0;
	private speech = 0;
	private quiet = 0;
	private talking = false;
	private tooLong = false;
	private readonly perMs: number;
	private readonly pauseMs: number;

	constructor(sampleRate: number, pauseMs = PIECE_PAUSE_MS) {
		this.perMs = sampleRate / 1000;
		this.pauseMs = pauseMs;
	}

	/** How much of it is kept, in samples. */
	get kept(): number {
		return this.length;
	}

	/** What is being said right now, from its start. */
	get current(): readonly Float32Array[] {
		return this.talking ? this.frames : [];
	}

	/** The piece this frame ends; without samples if it was too long or a click. */
	frame(frame: Float32Array, speech: boolean): { samples: Float32Array | null } | null {
		if (!this.talking && !speech) {
			this.keep(frame);
			while (this.length > LEAD_MS * this.perMs) this.length -= this.frames.shift()?.length ?? 0;
			return null;
		}
		this.talking = true;
		if (!this.tooLong) this.keep(frame);
		if (speech) this.speech += frame.length;
		this.quiet = speech ? 0 : this.quiet + frame.length;
		if (this.length - this.quiet > PIECE_MAX_MS * this.perMs) {
			this.tooLong = true;
			this.frames = [];
			this.length = 0;
		}
		if (this.quiet < this.pauseMs * this.perMs) return null;
		const click = this.speech < PIECE_MIN_MS * this.perMs;
		const samples = this.tooLong || click ? null : this.joined();
		this.reset();
		return { samples };
	}

	reset() {
		this.frames = [];
		this.length = this.speech = this.quiet = 0;
		this.talking = this.tooLong = false;
	}

	private keep(frame: Float32Array) {
		this.frames.push(frame);
		this.length += frame.length;
	}

	private joined(): Float32Array {
		const out = new Float32Array(this.length);
		let at = 0;
		for (const f of this.frames) {
			out.set(f, at);
			at += f.length;
		}
		return out.subarray(0, Math.ceil(this.length - this.quiet + TRAIL_MS * this.perMs));
	}
}
