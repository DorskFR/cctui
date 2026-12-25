import { describe, expect, it } from 'vitest';
import { toggleQuote } from './quoteToggle';

/** `|` marks the caret, or both ends of the selection. */
function run(marked: string) {
	const start = marked.indexOf('|');
	const second = marked.indexOf('|', start + 1);
	const end = second === -1 ? start : second - 1;
	return show(toggleQuote(marked.replaceAll('|', ''), start, end));
}
const show = (r: ReturnType<typeof toggleQuote>) =>
	r.selStart === r.selEnd
		? `${r.text.slice(0, r.selStart)}|${r.text.slice(r.selStart)}`
		: `${r.text.slice(0, r.selStart)}|${r.text.slice(r.selStart, r.selEnd)}|${r.text.slice(r.selEnd)}`;

describe('toggleQuote', () => {
	it('adds a quote to every selected line and leaves the others', () => {
		expect(run('zero\n|one\ntwo|\nthree')).toBe('zero\n|> one\n> two|\nthree');
	});

	it('removes one level, spaced or bare', () => {
		expect(run('|> one\n>two\n> > three|\nask')).toBe('|one\ntwo\n> three|\nask');
	});

	it('quotes every line when only some are quoted', () => {
		expect(run('|> one\ntwo|')).toBe('|> > one\n> two|');
	});

	it('gives blank lines a bare mark and ignores them when deciding', () => {
		expect(run('|one\n\ntwo|')).toBe('|> one\n>\n> two|');
		expect(run('|> one\n\n> two|')).toBe('|one\n\ntwo|');
	});

	it('takes the line of the caret when nothing is selected', () => {
		expect(run('one\ntw|o\nthree')).toBe('one\n> tw|o\nthree');
		expect(run('one\n> tw|o\nthree')).toBe('one\ntw|o\nthree');
		expect(run('one\n>| two')).toBe('one\n|two');
		expect(run('|')).toBe('>|');
	});

	it('takes whole lines when the selection starts and ends mid-line', () => {
		expect(run('zero\non|e\ntw|o\nthree')).toBe('zero\n|> one\n> two|\nthree');
	});

	it('leaves out a line the selection only reaches the start of', () => {
		expect(run('|one\n|two')).toBe('|> one|\ntwo');
	});

	it('restores the text when pressed twice', () => {
		for (const text of ['one\n\n  two\n   \nthree', '> one\ntwo', '\n\n', '']) {
			const once = toggleQuote(text, 0, text.length);
			expect(once.text).not.toBe(text);
			expect(toggleQuote(once.text, once.selStart, once.selEnd).text).toBe(text);
		}
	});
});
