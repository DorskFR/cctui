/** Tells the user from the echo of a reply in what the microphone hears. The
 *  browser's own cancellation leaves some, most of all on a phone speaker, and
 *  the detector scores it as the speech it is: only its level gives it away. */

/** How far back a sound still played can reach the microphone: output latency
 *  and the room. */
const REACH_MS = 600;
/** Audible reply needed before its echo's level is known. */
const LEARN_MS = 1_000;
/** Frames the echo's level is taken over, newest last. */
const MEMORY_MS = 8_000;
const QUANTILE = 0.75;
const MARGIN = 1.7;
/** The echo's level may rise this much a second, as when the volume is turned
 *  up; faster is more likely the user. */
const RISE = 1.2;
const SILENT = 0.005;

export class EchoGuard {
	private played: number[] = [];
	private ratios: number[] = [];
	private known: number | null = null;
	private readonly frames: (ms: number) => number;
	private readonly rise: number;

	constructor(frameMs: number) {
		this.frames = (ms) => Math.round(ms / frameMs);
		this.rise = RISE ** (frameMs / 1000);
	}

	/** One frame: what the microphone heard and what the page played, as
	 *  levels. `true` when the reply cannot account for it. */
	frame(heard: number, played: number): boolean {
		this.played.push(played);
		if (this.played.length > this.frames(REACH_MS)) this.played.shift();
		const reply = Math.max(...this.played);
		if (reply < SILENT) return true;
		this.ratios.push(heard / reply);
		if (this.ratios.length > this.frames(MEMORY_MS)) this.ratios.shift();
		this.learn();
		return this.known !== null && heard > reply * this.known * MARGIN;
	}

	/** The reply ended; its echo's level is where the next one starts from. */
	settle() {
		this.ratios = [];
		this.played = [];
	}

	private learn() {
		if (this.ratios.length < this.frames(LEARN_MS)) return;
		const sorted = [...this.ratios].sort((a, b) => a - b);
		const now = sorted[Math.floor(sorted.length * QUANTILE)];
		this.known = this.known === null ? now : Math.min(now, this.known * this.rise);
	}
}
