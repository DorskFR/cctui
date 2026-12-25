import { describe, expect, it } from 'vitest';
import { EchoGuard } from './echoGuard';

const FRAME_MS = 32;
const REPLY = [0.02, 0.09, 0.12, 0.05, 0.01, 0.1, 0.07, 0.03];

/** Feeds `ms` of a reply heard back `echo` times as loud, plus `user`; how
 *  much of it was judged louder than the echo, in ms. */
function over(g: EchoGuard, ms: number, echo: number, user = 0) {
	let loud = 0;
	for (let i = 0; i < ms / FRAME_MS; i++) {
		const played = REPLY[i % REPLY.length];
		if (g.frame(Math.hypot(played * echo, user), played)) loud += FRAME_MS;
	}
	return loud;
}

describe('EchoGuard', () => {
	it.each([1, 0.25, 0.05])('explains a reply heard back %s times as loud', (echo) => {
		expect(over(new EchoGuard(FRAME_MS), 6000, echo)).toBe(0);
	});

	it('hears the user over the echo of a reply', () => {
		const g = new EchoGuard(FRAME_MS);
		over(g, 1500, 0.25);
		expect(over(g, 640, 0.25, 0.1)).toBe(640);
	});

	it('knows the echo from the reply before: a user is heard from the start of the next', () => {
		const g = new EchoGuard(FRAME_MS);
		expect(over(new EchoGuard(FRAME_MS), 640, 0.25, 0.1)).toBe(0);
		over(g, 1500, 0.25);
		g.settle();
		expect(over(g, 640, 0.25, 0.1)).toBe(640);
	});

	it('hears everything while nothing plays', () => {
		expect(new EchoGuard(FRAME_MS).frame(0.001, 0)).toBe(true);
	});
});
