import { bandsBetween, type Envelope } from './envelope';
import { Following, type Judgement } from './following';
import { bandLevels } from './soundBands';

/** Tells the user from the echo of a reply in what the microphone hears. The
 *  browser's own cancellation leaves some, most of all on a phone speaker, and
 *  the detector scores it as the speech it is. It is no louder than what is
 *  played, less what is lost on the way, and it follows it. */

/** How far back a sound still played can reach the microphone: output latency
 *  and the room. */
const REACH_MS = 600;
/** Audible reply needed before its echo's level is known. */
const LEARN_MS = 1_000;
/** Frames the echo's level is taken over, newest last. */
const MEMORY_MS = 8_000;
const QUANTILE = 0.92;
/** How much louder than the echo the user must be. */
const MARGIN = { normal: 1.2, louder: 1.7 };
/** The echo's level may rise this much a second, as when the volume is turned
 *  up; faster is more likely the user. */
const RISE = 1.2;
const SILENT = 0.005;

/** Above this it is the echo that follows the reply, below the next it is not. */
const ECHO_ALIKE = 0.75;
/** Over a whole window, chance never makes somebody else this much alike. */
const SURELY_ALIKE = 0.85;
const TALK_ALIKE = 0.7;
/** And this loud in the reply's pauses it is somebody: an echo of which only
 *  pieces get through follows the reply badly, but is quiet there. */
const TALK_IN_PAUSES = 0.45;
/** As little alike as this it is somebody anyway. */
const TALK_UNLIKE = 0.35;
/** Up to this many times the level known, sound that has just followed the reply
 *  is its echo, turned up. */
const TURNED_UP = 3;
const JUST_NOW_MS = 900;
const NO_SPEECH = 0.3;

export type Louder = keyof typeof MARGIN;

/** Where in a sound its player is. */
export interface Spot {
	sound: Envelope;
	/** In seconds. */
	at: number;
	rate: number;
}

/** What `frame` can tell more from. */
export interface Near {
	mic: Float32Array;
	/** Null when nothing plays, or the browser cannot say what. */
	spot: Spot | null;
	/** How sure the detector is of speech. */
	speech: number;
}

/** Where the player was at each frame. A busy page is told of several frames at
 *  once, and reads for all of them where the player is by then: such a reading is
 *  too late, never too early, and a better one corrects those before it. */
class Clock {
	private sound: Envelope | null = null;
	private ahead: number[] = [];
	private frames = 0;
	private best = 0;
	private readonly keep: number;

	constructor(keep: number) {
		this.keep = keep;
	}

	/** What sounded during the frame, and during those before it if that has to
	 *  be corrected: the last one first. */
	read({ sound, at }: Spot, step: number): number[][] {
		if (sound !== this.sound) {
			this.sound = sound;
			this.ahead = [];
			this.frames = 0;
		}
		this.frames++;
		this.ahead.push(at - this.frames * step);
		if (this.ahead.length > this.keep) this.ahead.shift();
		const before = this.best;
		this.best = Math.min(...this.ahead);
		const again = before - this.best > step / 4 ? this.ahead.length : 1;
		return Array.from({ length: again }, (_, ago) => {
			const to = this.best + (this.frames - ago) * step;
			return bandsBetween(sound, to - step, to);
		});
	}
}

const isTalk = ({ alike, inPauses }: Judgement) =>
	alike < TALK_UNLIKE || (alike < TALK_ALIKE && inPauses > TALK_IN_PAUSES);

export class EchoGuard {
	private played: number[] = [];
	private ratios: number[] = [];
	private known: number | null = null;
	/** Frames that followed the reply, in the whole call. */
	private echoes = 0;
	private surely = false;
	private readonly following: Following;
	private readonly clock: Clock;
	private bands: ((mic: Float32Array) => number[]) | null = null;
	private readonly frameMs: number;
	private readonly frames: (ms: number) => number;
	private readonly rise: number;

	constructor(frameMs: number) {
		this.frameMs = frameMs;
		this.frames = (ms) => Math.round(ms / frameMs);
		this.rise = RISE ** (frameMs / 1000);
		this.following = new Following(frameMs, REACH_MS);
		this.clock = new Clock(this.frames(LEARN_MS));
	}

	/** Of the last frame: the echo it was taken for is no chance. */
	get certain(): boolean {
		return this.surely;
	}

	/** The echo's level, as a share of what is played. */
	get level(): number | null {
		return this.known;
	}

	/** One frame: what the microphone heard and what the page played, as
	 *  levels. `true` when the reply cannot account for it, `false` when it
	 *  does, `null` when it is too early to tell. */
	frame(heard: number, played: number, louder: Louder = 'normal', near?: Near): boolean | null {
		this.played.push(played);
		if (this.played.length > this.frames(REACH_MS)) this.played.shift();
		const compared = this.compare(played, near);
		const reply = Math.max(...this.played);
		if (reply < SILENT) return true;
		const judged = compared ? this.following.judge() : null;
		const talk = !!judged && isTalk(judged);
		const echo = !!judged && judged.alike > ECHO_ALIKE;
		if (echo) this.echoes++;
		this.surely = judged ? judged.alike > SURELY_ALIKE && this.following.full : !compared;
		const told = judged || !compared || this.following.length >= this.frames(LEARN_MS);
		// What may be the user is not learned as the echo. Silence is, once an echo
		// would have had the time to arrive.
		const silence = !!near && near.speech < NO_SPEECH && this.following.length > this.frames(REACH_MS);
		if ((told && !talk) || silence) this.learn(heard / reply);
		if (this.known !== null && heard > reply * this.known * MARGIN[louder]) {
			if (heard > reply * this.known * TURNED_UP || !this.justFollowed()) return true;
			return false;
		}
		if (talk && (louder === 'normal' || this.echoes < this.frames(LEARN_MS))) return true;
		return echo || !judged && told ? false : null;
	}

	/** The reply ended; its echo's level is where the next one starts from. */
	settle() {
		this.ratios = [];
		this.played = [];
		this.following.clear();
	}

	/** Whether the reply's own level over time can be compared with. */
	private compare(played: number, near?: Near): boolean {
		if (!near || (played > 0 && !near.spot)) {
			this.following.clear();
			return false;
		}
		const { mic, spot } = near;
		this.bands ??= bandLevels((mic.length * 1000) / this.frameMs);
		const step = (this.frameMs / 1000) * (spot?.rate ?? 1);
		this.following.frame(this.bands(mic), spot ? this.clock.read(spot, step) : [[0, 0, 0]]);
		return true;
	}

	private justFollowed(): boolean {
		const j = this.following.judge(JUST_NOW_MS);
		return !!j && j.alike > ECHO_ALIKE && j.inPauses < TALK_IN_PAUSES;
	}

	private learn(ratio: number) {
		this.ratios.push(ratio);
		if (this.ratios.length > this.frames(MEMORY_MS)) this.ratios.shift();
		if (this.ratios.length < this.frames(LEARN_MS)) return;
		const sorted = [...this.ratios].sort((a, b) => a - b);
		const now = sorted[Math.floor(sorted.length * QUANTILE)];
		this.known = this.known === null ? now : Math.min(now, this.known * this.rise);
	}
}
