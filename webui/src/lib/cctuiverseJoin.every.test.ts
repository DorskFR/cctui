import { expect, it, vi } from 'vitest';
import { ApiError } from './api';

const post = vi.fn();
vi.mock('./api', async (orig) => ({ ...(await orig<typeof import('./api')>()), api: { post: (...a: unknown[]) => post(...a) } }));
const { isSessionMissing, joinAfterSpawn } = await import('./cctuiverseJoin');

const missing = new ApiError(404, 'no such session');
const refused = new ApiError(410, 'invite already used');
const unknownInvite = new ApiError(404, 'no such invite');

// The new session joins once it is there: until then it is looked for, with pauses that double up to
// 4 s, and once more when the time is up. "No such session" is tried again while there is time, any
// other refusal ends it at once with its own words. Every history of four looks (there, not there,
// failed) and four answers, for two time limits.
it('joins as soon as the session is there', async () => {
	const looks = [true, false, null];
	const answers = ['joined', missing, refused, unknownInvite];
	const wrong: string[] = [];
	let cases = 0;
	for (let n = 0; n < 3 ** 4; n++)
		for (let k = 0; k < 4 ** 3; k++)
			for (const budgetMs of [1_000, 60_000]) {
				const seen = [0, 1, 2, 3].map((i) => looks[Math.floor(n / 3 ** i) % 3]);
				const said = [0, 1, 2].map((i) => answers[Math.floor(k / 4 ** i) % 4]);
				let [clock, looked, asked] = [0, 0, 0];
				const pauses: number[] = [];
				post.mockImplementation(async () => {
					const answer = said[Math.min(asked++, 2)];
					if (typeof answer !== 'string') throw answer;
					return { link: answer };
				});
				const got = await joinAfterSpawn('i', 's', 'l', {
					budgetMs,
					now: () => clock,
					sleep: async (ms) => {
						pauses.push(ms);
						clock += ms;
					},
					probe: async () => {
						const there = seen[Math.min(looked++, 3)];
						if (there === null) throw new Error('net');
						return there ? {} : null;
					}
				}).catch((e: Error) => e);
				// The instants something is done at, and what each of them brings.
				const instants = [0, 250, 750, 1_750, 3_750, ...Array.from({ length: 20 }, (_, i) => 7_750 + 4_000 * i)];
				let [want, wantLooks, wantAsks, there]: [unknown, number, number, boolean] = [null, 0, 0, false];
				for (const at of instants) {
					if (!there) there = seen[Math.min(wantLooks++, 3)] === true;
					if (!there && at < budgetMs) continue;
					want = said[Math.min(wantAsks++, 2)];
					if (want !== missing || at >= budgetMs) break;
				}
				cases++;
				const steps = pauses.every((ms, i) => ms === Math.min(250 * 2 ** i, 4_000));
				if (got !== want || looked !== wantLooks || asked !== wantAsks || !steps) wrong.push(JSON.stringify([seen, said, budgetMs, `${got}`, `${want}`, looked, asked]));
			}
	expect(wrong.slice(0, 5)).toEqual([]);
	for (const [e, race] of [[missing, true], [unknownInvite, false], [refused, false], [new ApiError(500, 'no such session'), false], [new Error('no such session'), false], [null, false]] as const)
		expect(isSessionMissing(e)).toBe(race);
	console.info(`akashi: {"cases": ${cases}, "complete": true}`);
});
