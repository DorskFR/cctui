import { describe, expect, it } from 'vitest';
import { blocks, nameIssue, proposeName } from './voiceName';

describe('names to call a session by', () => {
	it('says what is wrong with one', () => {
		expect(nameIssue(' ', [])).toBe('empty');
		expect(nameIssue('home', ['Home'])).toBe('taken');
		expect(nameIssue('Cancel', [])).toBe('command');
		expect(blocks('command')).toBe(true);
		expect(nameIssue('Nova', ['Nora'])).toBe('similar');
		expect(nameIssue('The slack overlord', [])).toBe('long');
		expect(nameIssue('Work', ['Home'])).toBe('opener');
		expect(nameIssue('Mango', ['Work', 'Home'])).toBeNull();
	});
	it('stops only what cannot work', () => {
		expect(['empty', 'taken', 'similar', 'long', 'opener', null].map((i) => blocks(i as never))).toEqual([
			true,
			true,
			false,
			false,
			false,
			false
		]);
	});
	it('proposes a word of the title that is still free', () => {
		expect(proposeName('fix the flaky checkout', [])).toBe('Flaky');
		expect(proposeName('fix the flaky checkout', ['Flaky'])).toBe('Checkout');
		expect(proposeName('a b', [])).toBe('');
	});
});
