import { BANDS } from './soundBands';

/** What is compared: long enough for a few syllables of each. */
const WINDOW_MS = 1500;
/** Too little to tell before. */
const EVIDENCE_MS = 800;
/** A level counts against what surrounds it this far on either side: how loud
 *  the echo is, and that it slowly changes, says nothing. */
const AROUND_MS = 580;
/** Quieter than this share of its surroundings, the reply pauses. */
const PAUSE = 0.5;
const FLOOR = 3e-4;

export interface Judgement {
	/** How well the microphone's level follows the reply's, at the delay that
	 *  suits best: 1 for its echo, about 0.4 for somebody talking. */
	alike: number;
	/** How loud the microphone is in the reply's pauses, against the rest: an
	 *  echo is quiet there even if only pieces of it get through. */
	inPauses: number;
}

type Rows = number[][];

/** One band of `rows`, each level against its surroundings. */
function contrast(rows: Rows, band: number, around: number): number[] {
	const at = (i: number) => rows[Math.max(0, i)][band];
	const smooth = rows.map((_, i) => (at(i - 2) + at(i - 1) + at(i)) / 3);
	const sums = [0];
	for (const v of smooth) sums.push(sums[sums.length - 1] + v);
	return smooth.map((v, i) => {
		const from = Math.max(0, i - around);
		const to = Math.min(smooth.length, i + around + 1);
		return v / ((sums[to] - sums[from]) / (to - from) + FLOOR);
	});
}

/** Compares what the microphone hears with what is played, over the delay a
 *  sound can have on its way. */
export class Following {
	private heard: Rows = [];
	private played: Rows = [];
	private readonly frames: (ms: number) => number;
	private readonly delays: number;

	constructor(frameMs: number, reachMs: number) {
		this.frames = (ms) => Math.round(ms / frameMs);
		this.delays = this.frames(reachMs);
	}

	/** `played` last, before it and so on, as far as that is to be corrected. */
	frame(heard: number[], [played, ...before]: Rows) {
		for (const [i, row] of before.entries()) {
			const at = this.played.length - 1 - i;
			if (at >= 0) this.played[at] = row;
		}
		this.heard.push(heard);
		this.played.push(played);
		if (this.heard.length < this.frames(WINDOW_MS) + this.delays) return;
		this.heard.shift();
		this.played.shift();
	}

	get length(): number {
		return this.heard.length;
	}

	/** There is a whole window to judge by. */
	get full(): boolean {
		return this.heard.length >= this.frames(WINDOW_MS);
	}

	clear() {
		this.heard = [];
		this.played = [];
	}

	/** Null while there is too little to tell, or the reply never pauses. */
	judge(ms = WINDOW_MS): Judgement | null {
		const have = this.heard.length;
		const enough = this.frames(EVIDENCE_MS);
		if (have < enough) return null;
		const bands = Array.from({ length: BANDS }, (_, b) => ({
			heard: contrast(this.heard, b, this.frames(AROUND_MS)),
			played: contrast(this.played, b, this.frames(AROUND_MS))
		}));
		let alike = -1;
		let inPauses = Number.POSITIVE_INFINITY;
		for (let delay = 0; delay < this.delays; delay++) {
			const n = Math.min(this.frames(ms), have - delay);
			if (n < enough * 0.75) break;
			let weights = 0;
			let sum = 0;
			const quiet = { sum: 0, n: 0 };
			const loud = { sum: 0, n: 0 };
			for (const band of bands) {
				const x = band.played.slice(have - delay - n, have - delay);
				const y = band.heard.slice(have - n);
				const { r, weight } = correlation(x, y);
				sum += r * weight;
				weights += weight;
				for (let i = 0; i < n; i++) {
					const to = x[i] < PAUSE ? quiet : loud;
					to.sum += y[i];
					to.n++;
				}
			}
			alike = Math.max(alike, weights ? sum / weights : 0);
			if (quiet.n < 4 * BANDS || !loud.sum) continue;
			inPauses = Math.min(inPauses, quiet.sum / quiet.n / (loud.sum / loud.n));
		}
		return Number.isFinite(inPauses) ? { alike, inPauses } : null;
	}
}

/** `weight`: how much there is of `y` to follow anything. */
function correlation(x: number[], y: number[]): { r: number; weight: number } {
	const n = x.length;
	const mx = x.reduce((a, b) => a + b, 0) / n;
	const my = y.reduce((a, b) => a + b, 0) / n;
	let xy = 0;
	let xx = 0;
	let yy = 0;
	for (let i = 0; i < n; i++) {
		xy += (x[i] - mx) * (y[i] - my);
		xx += (x[i] - mx) ** 2;
		yy += (y[i] - my) ** 2;
	}
	if (xx < 1e-3 * n || !yy) return { r: 0, weight: 0 };
	return { r: xy / Math.sqrt(xx * yy), weight: yy };
}
