// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from 'vitest';
import { renderMarkdown } from './markdown';
import { bubbleMarkdown, rangeMarkdown, selectedRange } from './selectionMarkdown';

const bubble = (src: string, own = false) => {
	const el = document.createElement('div');
	el.className = 'bubble';
	el.innerHTML = renderMarkdown(src, { sessionId: 's1', own });
	document.body.append(el);
	return el;
};
const all = (el: Element) => {
	const r = document.createRange();
	r.selectNodeContents(el);
	return rangeMarkdown(el, r);
};
/** From the first occurrence of `from` to the end of `to`. */
const part = (el: Element, from: string, to: string) => {
	const r = document.createRange();
	const walk = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
	let begun = false;
	for (let n = walk.nextNode() as Text | null; n; n = walk.nextNode() as Text | null) {
		const a = begun ? -1 : n.data.indexOf(from);
		if (a !== -1) {
			r.setStart(n, a);
			begun = true;
		}
		const b = begun ? n.data.indexOf(to, Math.max(a, 0)) : -1;
		if (b !== -1) {
			r.setEnd(n, b + to.length);
			return rangeMarkdown(el, r);
		}
	}
	throw new Error(`${from}…${to} not found`);
};
afterEach(() => {
	window.getSelection()?.removeAllRanges();
	document.body.innerHTML = '';
});

describe('page to Markdown', () => {
	it.each([
		'plain **bold** _it_ ~~gone~~ `code` **_both_**',
		'see [the docs](https://x.dev/a_b) and https://x.dev/c',
		'# One\n## Two\n### Three **b**',
		'- a\n- b **c**\n  more\n  - d\n    - e\n- f',
		'1. a\n2. b\n   - c\n7. d',
		'1. a\n\n2. b',
		'- [ ] todo\n- [x] done',
		'> quoted **b**\n> - x\n>\n> > deep',
		'```ts\nconst a = 1;\n\n  b();\n```',
		'run:\n```sh\nls\n```\nthen',
		'| a | b | c |\n|---|:-:|--:|\n| **x** | y\\|z | `w` |',
		'a\n\n---\n\nb',
		'first\nsecond\n\nthird',
		'snake_case 2*3*4 **/*.ts',
		'![shot](cctui-img://s1/img-1)'
	])('gives back %j', (src) => {
		expect(all(bubble(src))).toBe(src);
	});

	it('keeps blocks apart, as other readers need it', () => {
		expect(all(bubble('x\n- a\n1. b\nc | d\n---|---\ne | f\ny'))).toBe(
			'x\n- a\n\n1. b\n\n| c | d |\n|---|---|\n| e | f |\n\ny'
		);
	});

	it('writes bold typed with one star so that it means bold everywhere', () => {
		expect(all(bubble('*x*', true))).toBe('**x**');
	});

	it('gives half a line for half a line', () => {
		expect(part(bubble('one **two three** four'), 'three', 'fo')).toBe('**three** fo');
		expect(part(bubble('## Some title'), 'title', 'title')).toBe('title');
		expect(part(bubble('- one two\n- three'), 'two', 'three')).toBe('two\n- three');
		expect(part(bubble('```js\nlet a = 1;\nlet b;\n```'), 'a =', '1')).toBe('a = 1');
		expect(part(bubble('> one two'), 'two', 'two')).toBe('two');
	});

	it('keeps the mark of a line selected from its first word', () => {
		expect(part(bubble('## Some title'), 'Some', 'Some')).toBe('## Some');
		expect(part(bubble('3. one\n4. two'), 'one', 'two')).toBe('3. one\n4. two');
	});

	it('keeps the language of a part of a code block', () => {
		expect(part(bubble('```js\nlet a = 1;\nlet b = 2;\nc();\n```'), 'b = ', 'c')).toBe('```js\nb = 2;\nc\n```');
	});

	it('gives a part of a table its header row, one cell just its text', () => {
		const el = bubble('| h | i |\n|---|---|\n| a | b |\n| c | d |');
		expect(part(el, 'c', 'd')).toBe('| h | i |\n|---|---|\n| c | d |');
		expect(part(el, 'b', 'b')).toBe('b');
	});
});

describe('selectedRange', () => {
	const select = (a: Node, ao: number, b: Node, bo: number) => {
		const r = document.createRange();
		r.setStart(a, ao);
		r.setEnd(b, bo);
		const sel = window.getSelection();
		sel?.removeAllRanges();
		sel?.addRange(r);
	};

	it('takes a selection inside one message only', () => {
		const [a, b] = [bubble('one'), bubble('two')];
		select(a.firstChild as Node, 0, b.firstChild as Node, 2);
		expect(selectedRange(a)).toBeNull();
		expect(selectedRange(b)).toBeNull();
		select(a.firstChild as Node, 1, a.firstChild as Node, 3);
		expect(bubbleMarkdown(a)).toBe('ne');
		expect(bubbleMarkdown(b)).toBeNull();
	});

	it('takes a triple click, which ends at the start of what follows', () => {
		const [a, b] = [bubble('one'), bubble('two')];
		select(a.firstChild as Node, 0, b, 0);
		expect(bubbleMarkdown(a)).toBe('one');
	});
});
