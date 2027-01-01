const LOW_HZ = 600;
const HIGH_HZ = 1800;
export const BANDS = 3;

/** A two-pole filter that goes on from the samples before. */
function filter(hz: number, sampleRate: number, high: boolean): (x: number) => number {
	const w = (2 * Math.PI * hz) / sampleRate;
	const cos = Math.cos(w);
	const a = Math.sin(w) / Math.SQRT2;
	const b1 = high ? -(1 + cos) : 1 - cos;
	const b0 = Math.abs(b1) / 2;
	let x1 = 0;
	let x2 = 0;
	let y1 = 0;
	let y2 = 0;
	return (x) => {
		const y = (b0 * x + b1 * x1 + b0 * x2 + 2 * cos * y1 - (1 - a) * y2) / (1 + a);
		x2 = x1;
		x1 = x;
		y2 = y1;
		y1 = y;
		return y;
	};
}

/** The level of a sound below, between and above two frequencies, piece by piece. */
export function bandLevels(sampleRate: number): (samples: Float32Array) => number[] {
	const low = filter(LOW_HZ, sampleRate, false);
	const rest = filter(LOW_HZ, sampleRate, true);
	const middle = filter(HIGH_HZ, sampleRate, false);
	const high = filter(HIGH_HZ, sampleRate, true);
	return (samples) => {
		let l = 0;
		let m = 0;
		let h = 0;
		for (const x of samples) {
			l += low(x) ** 2;
			m += middle(rest(x)) ** 2;
			h += high(x) ** 2;
		}
		return [l, m, h].map((sum) => Math.sqrt(sum / (samples.length || 1)));
	};
}
