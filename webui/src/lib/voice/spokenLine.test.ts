import { describe, expect, it } from 'vitest';
import { spokenLineKey } from './spokenLine.ts';

const line = (key: string, text: string, role = 'assistant') => ({ key, text, role });

describe('the message a voice is reading', () => {
	const lines = [
		line('a', 'The tests pass. I am **done**.'),
		line('u', 'Is the build green?', 'user'),
		line('b', 'See [the docs](https://example.com/x) for `more`:\n\n- The build is green.\n- I am done.')
	];

	it('is found although markdown and links are not spoken', () => {
		expect(spokenLineKey(lines, 'See the docs for more:')).toBe('b');
		expect(spokenLineKey(lines, 'The build is green.')).toBe('b');
		expect(spokenLineKey(lines, 'The tests pass.')).toBe('a');
	});

	it('stays with the message being read when another one holds the sentence too', () => {
		expect(spokenLineKey(lines, 'I am done.', 'a')).toBe('a');
		expect(spokenLineKey(lines, 'I am done.', 'b')).toBe('b');
		expect(spokenLineKey(lines, 'I am done.')).toBe('b');
	});

	it('is none for words no assistant message holds', () => {
		expect(spokenLineKey(lines, 'Switched to Home.')).toBeNull();
		expect(spokenLineKey(lines, 'Is the build green?')).toBeNull();
	});

	it('does not move on a sentence too short to tell', () => {
		expect(spokenLineKey(lines, '1.', 'a')).toBe('a');
	});
});
