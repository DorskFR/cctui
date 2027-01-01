import { describe, expect, it } from 'vitest';
import { EchoGuard, type Louder } from './echoGuard';
import { measure } from './envelope';
import { rms } from './pcm';
import { FRAME, FRAME_MS, heardIn, RATE, speechLike } from './speechLike.fixture';

interface Page {
	/** How late the page reads the position for this frame, in frames. */
	late?: (frame: number) => number;
	louder?: Louder;
	guard?: EchoGuard;
}

/** When the voice loop would stop the reply: 0.4 s of what the guard lets
 *  through, less what it does not. In seconds; null for never. */
function stopped(reply: Float32Array, mic: Float32Array, { late = () => 0, louder, guard = new EchoGuard(FRAME_MS) }: Page = {}) {
	const sound = measure(reply, RATE);
	let count = 0;
	for (let n = 0; (n + 1) * FRAME <= mic.length; n++) {
		const frame = mic.subarray(n * FRAME, (n + 1) * FRAME);
		const at = ((n + 1 + late(n)) * FRAME) / RATE;
		const hop = Math.floor(at / 0.02);
		const level = Math.max(...sound.levels.slice(Math.max(0, hop - 12), hop + 2));
		const speech = rms(frame) > 0.01 ? 0.95 : 0.05;
		const over = guard.frame(rms(frame), level, louder, { mic: frame, spot: { sound, at, rate: 1 }, speech });
		if (speech < 0.8) continue;
		count = Math.max(0, count + (over ? FRAME_MS : over === null ? -FRAME_MS / 4 : -FRAME_MS));
		if (count >= 400) return (n * FRAME_MS) / 1000;
	}
	return null;
}

const SEEDS = [1, 2, 3, 4];
const SECONDS = 6;

describe('EchoGuard told what the reply sounds like', () => {
	it('never takes the echo for the user, however loud, late or coloured it is', () => {
		const cut: string[] = [];
		for (const seed of SEEDS)
			for (const echo of [0.05, 0.3, 1.2])
				for (const delay of [0, 120, 500]) {
					const reply = speechLike(seed, SECONDS);
					if (stopped(reply, heardIn(reply, echo, delay)) !== null) cut.push(`${seed}: ${echo} after ${delay} ms`);
				}
		expect(cut).toEqual([]);
	});

	it('nor one that gets louder halfway, as when the volume is turned up', () => {
		for (const seed of SEEDS) {
			const reply = speechLike(seed, SECONDS);
			const mic = heardIn(reply, 0.3).map((v, i) => (i > 3.5 * RATE ? 2.2 * v : v));
			expect(stopped(reply, mic), `${seed}`).toBeNull();
		}
	});

	it('nor on a busy page, which reads the position for several frames at once', () => {
		for (const seed of SEEDS) {
			const reply = speechLike(seed, SECONDS);
			expect(stopped(reply, heardIn(reply, 0.6), { late: (n) => 7 - (n % 8) }), `${seed}`).toBeNull();
		}
	});

	/** Seconds from the user's first word until the reply stops. */
	function waits(from: number, louder: Louder): number[] {
		return SEEDS.flatMap((seed) =>
			[0, 0.1, 0.4].map((echo) => {
				const reply = speechLike(seed, SECONDS);
				const at = stopped(reply, heardIn(reply, echo, 120, speechLike(seed + 40, 4, 0.13), from), { louder });
				return at === null || at < from ? Number.POSITIVE_INFINITY : at - from;
			})
		);
	}

	it.each(['normal', 'louder'] as const)('lets a voice through over the first reply of a call, wherever cancelling works: %s', (louder) => {
		for (const from of [0, 0.3, 2]) {
			const waited = waits(from, louder).sort((a, b) => a - b);
			expect(waited[waited.length / 2 - 1], `from ${from} s, half of them`).toBeLessThan(from < 1 ? 2 : 1);
			expect(waited.at(-1), `from ${from} s, the last one`).toBeLessThan(3);
		}
	});

	it('learns from silence too: with headphones a voice later in the reply gets through at once', () => {
		for (const louder of ['normal', 'louder'] as const) {
			for (const seed of SEEDS) {
				const reply = speechLike(seed, SECONDS);
				const at = stopped(reply, heardIn(reply, 0, 120, speechLike(seed + 40, 3, 0.13), 2), { louder });
				expect(at, `${seed} ${louder}`).toBeLessThan(2.8);
			}
		}
	});

	it('lets a voice no louder than the echo through, unless it must be clearly louder', () => {
		const through = (louder: Louder) =>
			SEEDS.filter((seed) => {
				const reply = speechLike(seed, SECONDS);
				return stopped(reply, heardIn(reply, 0.6, 120, speechLike(seed + 40, 5, 0.05), 2), { louder }) !== null;
			}).length;
		expect(through('normal')).toBe(SEEDS.length);
		expect(through('louder')).toBeLessThan(SEEDS.length / 2);
	});

	it('does not learn the user as the echo: the next reply is stopped as soon', () => {
		const guard = new EchoGuard(FRAME_MS);
		const reply = speechLike(1, SECONDS);
		stopped(reply, heardIn(reply, 0, 120, speechLike(41, SECONDS, 0.13)), { guard });
		guard.settle();
		const next = speechLike(2, SECONDS);
		const at = stopped(next, heardIn(next, 0, 120, speechLike(42, 5, 0.13), 2), { guard, louder: 'louder' });
		expect(at).toBeLessThan(3.2);
	});
});
