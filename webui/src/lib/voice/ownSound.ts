import { rms } from './pcm';

/** What a frame must hold besides our sound to count as someone else: a share
 *  of its level, and more than the room did before. A whisper may be no louder
 *  than a fan, and together they are 1.4 times as loud. */
const SHARE = 0.4;
const OVER_ROOM = 1.25;
/** Taking out the tones takes this share of anything else at most; a frame too
 *  short for that tells nothing. */
const MIN_ROOM = 5;
/** A small speaker adds these to a low tone it plays loud. */
const DISTORTION = [2, 3];
const LOW_HZ = 500;

/** Tells our own sound, as the microphone hears it, from anything else. The
 *  detector takes any low, warm sound for a voice; but which tones are in ours
 *  is known, so they can be taken out of a frame, however loud the echo. */
export class OwnSound {
	private readonly basis: Float32Array[] = [];
	private readonly rest: Float32Array;

	constructor(hz: readonly number[], frameLength: number, sampleRate: number) {
		this.rest = new Float32Array(frameLength);
		const tones = new Set(hz.flatMap((f) => (f < LOW_HZ ? [f, ...DISTORTION.map((n) => f * n)] : [f])));
		for (const f of tones) {
			if (f >= sampleRate / 2) continue;
			// Each tone in both phases, steady and swelling or fading.
			for (const phase of [0, Math.PI / 2]) {
				for (const slope of [0, 1]) {
					const v = new Float32Array(frameLength);
					for (let i = 0; i < frameLength; i++) {
						const swell = slope ? (2 * i) / frameLength - 1 : 1;
						v[i] = swell * Math.sin((2 * Math.PI * f * i) / sampleRate + phase);
					}
					this.add(v);
				}
			}
		}
	}

	private add(v: Float32Array) {
		const before = rms(v);
		for (let pass = 0; pass < 2; pass++) this.takeOut(v);
		const left = rms(v);
		if (left < before * 0.05) return;
		const scale = 1 / (left * Math.sqrt(v.length));
		this.basis.push(v.map((x) => x * scale));
	}

	private takeOut(v: Float32Array) {
		for (const b of this.basis) {
			let dot = 0;
			for (let i = 0; i < v.length; i++) dot += v[i] * b[i];
			for (let i = 0; i < v.length; i++) v[i] -= dot * b[i];
		}
	}

	/** Whether `frame` holds more than our sound in a room as loud as `room`. */
	someoneElse(frame: Float32Array, room: number): boolean {
		if (this.basis.length * MIN_ROOM > frame.length) return true;
		this.rest.set(frame);
		this.takeOut(this.rest);
		const left = rms(this.rest);
		return left > room * OVER_ROOM && left > rms(frame) * SHARE;
	}
}
