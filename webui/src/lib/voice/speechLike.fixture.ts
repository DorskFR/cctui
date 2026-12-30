/** Sound with the shape of speech and none of its words: syllables of changing
 *  length, loudness and colour, with gaps and now and then a pause. */
export const RATE = 16_000;
export const FRAME = 512;
export const FRAME_MS = 32;

function random(seed: number) {
	let s = seed;
	return () => {
		s = (s * 48_271) % 2_147_483_647;
		return s / 2_147_483_647;
	};
}

export function speechLike(seed: number, seconds: number, level = 0.09): Float32Array {
	const r = random(seed * 7919 + 1);
	const out = new Float32Array(Math.round(seconds * RATE));
	const tones = [220 + 80 * r(), 900 + 300 * r(), 2600 + 600 * r()];
	let at = 0;
	while (at < out.length) {
		const length = Math.round((0.09 + 0.17 * r()) * RATE);
		const loud = level * (0.5 + 1.6 * r());
		const colour = [0.4 + r(), 0.2 + r(), r() ** 2];
		const norm = Math.hypot(...colour) / Math.SQRT2;
		for (let i = 0; i < length && at + i < out.length; i++) {
			const swell = 0.15 + 0.85 * Math.sin((Math.PI * i) / length);
			let v = 0;
			for (let b = 0; b < 3; b++) v += colour[b] * Math.sin((2 * Math.PI * tones[b] * (at + i)) / RATE);
			out[at + i] = (loud * swell * v) / norm;
		}
		at += length + Math.round((r() < 0.12 ? 0.25 + 0.15 * r() : 0.01 + 0.05 * r()) * RATE);
	}
	return out;
}

/** What the microphone hears: the reply `echo` times as loud and `delayMs` later,
 *  the user from `from` seconds on, and the room. */
export function heardIn(reply: Float32Array, echo: number, delayMs = 120, user?: Float32Array, from = 0, seed = 5): Float32Array {
	const r = random(seed);
	const delay = Math.round((delayMs * RATE) / 1000);
	const start = Math.round(from * RATE);
	return reply.map((_, i) => (reply[i - delay] ?? 0) * echo + (user?.[i - start] ?? 0) + (r() - 0.5) * 0.004);
}
