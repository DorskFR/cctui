/** Cuts one utterance into parts the voice socket transcribes while the
 *  user is still talking. VAD frames are the only source of samples, so
 *  parts neither overlap nor skip. */

export interface ChunkerOptions {
	sampleRate: number;
	minPartMs: number;
	pauseMs: number;
	/** Must stay under the server's per-chunk cap (30 s). */
	maxPartMs: number;
	preRollMs: number;
	speechThreshold: number;
}

export const CHUNKER_DEFAULTS: ChunkerOptions = {
	sampleRate: 16_000,
	minPartMs: 3_000,
	pauseMs: 400,
	maxPartMs: 28_000,
	preRollMs: 800,
	speechThreshold: 0.3
};

/** `samples` is empty only when `last`: the utterance ended after a flush. */
export type PartSink = (samples: Float32Array, last: boolean) => void;

export class UtteranceChunker {
	private readonly emit: PartSink;
	private readonly opts: ChunkerOptions;
	private preRoll: Float32Array[] = [];
	private preRollSamples = 0;
	private frames: Float32Array[] = [];
	private buffered = 0;
	private quiet = 0;
	private speaking = false;
	private holding = false;
	private sent = 0;
	/** Set while the server transcribes live: a part goes out every this
	 *  much speech, with no pause needed. */
	private livePartMs: number | null = null;
	private minPartMs: number;
	private whole = false;
	private preRollMs: number;

	constructor(emit: PartSink, opts: Partial<ChunkerOptions> = {}) {
		this.emit = emit;
		this.opts = { ...CHUNKER_DEFAULTS, ...opts };
		this.minPartMs = this.opts.minPartMs;
		this.preRollMs = this.opts.preRollMs;
	}

	/** An utterance is being cut into parts. */
	get active(): boolean {
		return this.speaking;
	}

	/** How far what is kept from before an utterance reaches back. */
	get keptMs(): number {
		return (this.preRollSamples * 1000) / this.opts.sampleRate;
	}

	setLivePartMs(ms: number | null) {
		this.livePartMs = ms && ms > 0 ? ms : null;
	}

	/** Speech gathered before a pause sends a part; `null` restores the default. */
	setMinPartMs(ms: number | null) {
		this.minPartMs = ms && ms > 0 ? Math.min(ms, this.opts.maxPartMs) : this.opts.minPartMs;
	}

	/** Send each utterance in one piece, whatever part length the server asks
	 *  for; only `maxPartMs` still cuts. */
	setWhole(whole: boolean) {
		this.whole = whole;
	}

	/** Audio kept from before an utterance, 0 for none; `null` restores the default. */
	setPreRollMs(ms: number | null) {
		this.preRollMs = ms ?? this.opts.preRollMs;
	}

	/** Drops the audio kept from before an utterance. */
	forget() {
		this.preRoll = [];
		this.preRollSamples = 0;
	}

	/** Speech not yet known to be an utterance: the pre-roll stops trimming, up
	 *  to a part, so a later `start` keeps its beginning. `cancel` lets it go. */
	hold() {
		if (!this.speaking) this.holding = true;
	}

	start() {
		if (this.speaking) return;
		this.speaking = true;
		this.holding = false;
		this.frames = this.preRoll;
		this.buffered = this.preRollSamples;
		this.preRoll = [];
		this.preRollSamples = 0;
		this.quiet = 0;
		this.sent = 0;
	}

	frame(samples: Float32Array, speechProb: number) {
		if (!samples.length) return;
		if (!this.speaking) {
			this.preRoll.push(samples);
			this.preRollSamples += samples.length;
			const max = this.samples(this.holding ? this.opts.maxPartMs : this.preRollMs);
			while (this.preRoll.length && this.preRollSamples > max) {
				this.preRollSamples -= this.preRoll.shift()?.length ?? 0;
			}
			return;
		}
		this.frames.push(samples);
		this.buffered += samples.length;
		this.quiet = speechProb < this.opts.speechThreshold ? this.quiet + samples.length : 0;
		const paused =
			this.buffered >= this.samples(this.minPartMs) &&
			this.quiet >= this.samples(this.opts.pauseMs);
		const live = this.livePartMs !== null && this.buffered >= this.samples(this.livePartMs);
		const cut = !this.whole && (live || paused);
		if (cut || this.buffered >= this.samples(this.opts.maxPartMs)) this.flush(false);
	}

	end() {
		if (!this.speaking) return;
		this.speaking = false;
		if (this.buffered) this.flush(true);
		else if (this.sent) this.emit(new Float32Array(0), true);
		this.sent = 0;
	}

	cancel() {
		this.holding = false;
		if (!this.speaking) return;
		this.speaking = false;
		this.frames = [];
		this.buffered = 0;
		this.quiet = 0;
		if (this.sent) this.emit(new Float32Array(0), true);
		this.sent = 0;
	}

	private flush(last: boolean) {
		const out = new Float32Array(this.buffered);
		let at = 0;
		for (const f of this.frames) {
			out.set(f, at);
			at += f.length;
		}
		this.frames = [];
		this.buffered = 0;
		this.quiet = 0;
		this.sent++;
		this.emit(out, last);
	}

	private samples(ms: number): number {
		return Math.round((ms * this.opts.sampleRate) / 1000);
	}
}
