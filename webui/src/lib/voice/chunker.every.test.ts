import { afterAll, expect, it } from 'vitest';
import { UtteranceChunker } from './chunker';

let cases = 0;
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

const EVENTS = ['speech', 'quiet', 'start', 'end', 'cancel', 'hold', 'forget'] as const;
type Event = (typeof EVENTS)[number];
type Mode = 'pauses' | 'live' | 'whole';
type Part = [samples: number[], last: boolean];

// One sample is one millisecond. A pause is 2 of quiet after at least 4, a part has at most 8 and
// 3 are kept from before; the server asks for 3 while it streams.
const OPTS = { sampleRate: 1000, minPartMs: 4, pauseMs: 2, maxPartMs: 8, preRollMs: 3 };

/** Samples numbered from 1, so that loss, order and doubling show. */
function frames(course: readonly Event[]): number[][] {
	let at = 0;
	return course.map((e) => Array.from({ length: e === 'speech' ? 3 : e === 'quiet' ? 1 : 0 }, () => ++at));
}

function cut(course: readonly Event[], mode: Mode): Part[] {
	const parts: Part[] = [];
	const c = new UtteranceChunker((samples, last) => parts.push([Array.from(samples), last]), OPTS);
	if (mode !== 'pauses') c.setLivePartMs(3);
	c.setWhole(mode === 'whole');
	const samples = frames(course);
	course.forEach((e, i) => {
		if (e === 'speech' || e === 'quiet') c.frame(Float32Array.from(samples[i]), e === 'speech' ? 0.9 : 0.1);
		else c[e]();
	});
	return parts;
}

function wanted(course: readonly Event[], mode: Mode): Part[] {
	const parts: Part[] = [];
	const samples = frames(course);
	let before: number[][] = [];
	let open: number[] | null = null;
	let [held, sent, quiet] = [false, false, 0];
	course.forEach((e, i) => {
		if (e === 'speech' || e === 'quiet') {
			if (!open) {
				before.push(samples[i]);
				while (before.flat().length > (held ? 8 : 3)) before = before.slice(1);
				return;
			}
			open.push(...samples[i]);
			quiet = e === 'quiet' ? quiet + 1 : 0;
			const pause = mode === 'pauses' && open.length >= 4 && quiet >= 2;
			if (!pause && !(mode === 'live' && open.length >= 3) && open.length < 8) return;
			parts.push([open, false]);
			[open, sent, quiet] = [[], true, 0];
		} else if (e === 'start' && !open) {
			open = before.flat();
			[before, held, sent, quiet] = [[], false, false, 0];
		} else if (e === 'end' && open) {
			if (open.length || sent) parts.push([open, true]);
			open = null;
		} else if (e === 'cancel') {
			if (open && sent) parts.push([[], true]);
			[open, held] = [null, false];
		} else if (e === 'hold' && !open) held = true;
		else if (e === 'forget') before = [];
	});
	return parts;
}

// Every sample of an utterance, and the last ones before it, goes out once and in order; an
// utterance of which anything went out is closed by one last part, a cancelled one by an empty one;
// a part goes at a pause, at the length the server asks for or at the cap. Every course of five
// events from silence, and of four into an utterance in the two other modes, each closed by an end
// and one more utterance, which holds what was kept.
it('cuts every course of events without loss or doubling', () => {
	const wrong: string[] = [];
	const walk = (course: Event[], left: number, mode: Mode) => {
		if (left) {
			for (const e of EVENTS) walk([...course, e], left - 1, mode);
			return;
		}
		cases++;
		const all: Event[] = [...course, 'end', 'start', 'end'];
		const [got, want] = [JSON.stringify(cut(all, mode)), JSON.stringify(wanted(all, mode))];
		if (got !== want && wrong.length < 10) wrong.push(`${mode} ${course.join(' ')}: ${got}, not ${want}`);
	};
	walk([], 5, 'pauses');
	walk(['start'], 4, 'live');
	walk(['start'], 4, 'whole');
	expect(wrong).toEqual([]);
});
