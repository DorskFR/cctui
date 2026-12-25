import { describe, expect, it } from 'vitest';
import { PIECE_MAX_MS, PIECE_PAUSE_MS, ShortSpeech } from './shortSpeech';

const FRAME = 32;
const frames = (ms: number) => Math.ceil(ms / FRAME);

function run(steps: [ms: number, speech: boolean][]) {
	const short = new ShortSpeech(1000);
	const pieces: (number | null)[] = [];
	for (const [ms, speech] of steps) {
		for (let i = 0; i < frames(ms); i++) {
			const piece = short.frame(new Float32Array(FRAME).fill(speech ? 1 : 0), speech);
			if (piece) pieces.push(piece.samples && piece.samples.filter((v) => v === 1).length);
		}
	}
	return { pieces, short };
}

describe('ShortSpeech', () => {
	it('hands out a word once the pause after it is long enough, with a little around it', () => {
		const said = frames(480) * FRAME;
		expect(run([[1000, false], [480, true], [PIECE_PAUSE_MS - FRAME, false]]).pieces).toEqual([]);
		expect(run([[1000, false], [480, true], [PIECE_PAUSE_MS, false]]).pieces).toEqual([said]);
		expect(run([[480, true], [200, false], [480, true], [600, false]]).pieces, 'a short pause is part of it').toEqual([2 * said]);
	});

	it('hands out neither a long sentence nor a click', () => {
		const long = PIECE_MAX_MS + 500;
		expect(run([[long, true], [600, false], [480, true], [600, false]]).pieces).toEqual([null, frames(480) * FRAME]);
		expect(run([[64, true], [600, false]]).pieces).toEqual([null]);
	});

	it('knows what is being said right now', () => {
		expect(run([[1000, false]]).short.current).toHaveLength(0);
		expect(run([[1000, false], [320, true]]).short.current.length).toBeGreaterThan(frames(320));
	});
});
