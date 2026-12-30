import { describe, expect, it } from 'vitest';
import { DEFAULT_STOP_WORDS, MAX_STOP_WORDS, says, stopWords } from './stopWords';

describe('stop words', () => {
	it('are read as somebody types them', () => {
		expect(stopWords('stop, hold on ,, Arrête;ストップ、待って')).toEqual(['stop', 'hold on', 'Arrête', 'ストップ', '待って']);
		expect(stopWords('Stop, STOP!, stop')).toEqual(['Stop']);
		for (const none of ['', ' , ', '...', null, 4]) expect(stopWords(none)).toEqual([]);
		expect(stopWords(Array.from({ length: 50 }, (_, i) => `w${i}`))).toHaveLength(MAX_STOP_WORDS);
		expect(stopWords(DEFAULT_STOP_WORDS)).toEqual(DEFAULT_STOP_WORDS);
	});

	it('are found in what the reply says, but not inside its other words', () => {
		for (const [text, word] of [
			['I stop here.', 'stop'],
			['STOP!', 'stop'],
			['Hold  on, please.', 'hold on'],
			['Il arrete tout.', 'arrête'],
			['ARRÊTE.', 'arrête'],
			['ここでストップします', 'ストップ'],
			['少し待ってください', '待って']
		])
			expect(says(text, word), `${text} ${word}`).toBe(true);
		for (const [text, word] of [
			['It runs nonstop.', 'stop'],
			['The tests await a server.', 'wait'],
			['Hold it, then on.', 'hold on'],
			['', 'stop'],
			['ストック', 'ストップ']
		])
			expect(says(text, word), `${text} ${word}`).toBe(false);
	});
});
