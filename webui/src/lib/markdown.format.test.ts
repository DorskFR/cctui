// @vitest-environment happy-dom
import { describe, expect, it } from 'vitest';
import { renderMarkdown } from './markdown';

const dom = (src: string, own = false) => {
	const el = document.createElement('div');
	el.innerHTML = renderMarkdown(src, { own });
	return el;
};
/** The tags of the inline marks around each word, as `strong>em:word`. */
const marks = (src: string, own = false) => {
	const out: string[] = [];
	const walk = (n: Node, path: string[]) => {
		if (n.nodeType === 3 && n.textContent?.trim()) out.push(`${path.join('>')}:${n.textContent.trim()}`);
		for (const c of n.childNodes) walk(c, n.nodeName === 'DIV' ? [c.nodeName] : [...path, c.nodeName]);
	};
	walk(dom(src, own), []);
	return out.map((s) => s.replace(/>?#text/g, '').toLowerCase());
};

describe('emphasis', () => {
	it.each([
		['**x**', 'strong:x'],
		['__x__', 'strong:x'],
		['_x_', 'em:x'],
		['~~x~~', 'del:x'],
		['~x~', 'del:x'],
		['***x***', 'strong>em:x'],
		['**_~x~_**', 'strong>em>del:x'],
		['(**x**)', 'strong:x'],
		['**"x"**,', 'strong:"x"'],
		['これは**x**です', 'strong:x']
	])('%s', (src, want) => {
		expect(marks(src)).toContain(want);
	});

	it('reads *x* as bold in own messages and as italic elsewhere', () => {
		expect(marks('*x*', true)).toEqual(['strong:x']);
		expect(marks('*x*')).toEqual(['em:x']);
		expect(marks('**x** _y_', true)).toEqual(marks('**x** _y_'));
	});

	it.each([
		'snake_case_name',
		'2*3*4',
		'2 * 3 * 4',
		'~/a and ~/b',
		'**/*.ts',
		'**/*.ts and **/*.js',
		'src/*.js, *.ts',
		'*/5 * * * *',
		'f(*a, **k)',
		'__init__.py',
		'~5 min and ~10 min',
		'a ** b ** c',
		'**a\n\nb**'
	])('leaves %j as written', (src) => {
		for (const own of [true, false]) {
			const el = dom(src, own);
			expect(el.querySelector('strong, em, del')).toBeNull();
			expect(el.innerHTML.replace(/<br\s*\/?>/g, '\n')).toBe(src);
		}
	});

	it('leaves code and addresses alone', () => {
		const el = dom('`*a* _b_ ~c~` https://x.dev/_a_/*b*/c [l](https://x.dev/_a_)');
		expect(el.querySelector('strong, em, del')).toBeNull();
		expect(el.querySelector('code')?.textContent).toBe('*a* _b_ ~c~');
		expect([...el.querySelectorAll('a')].map((a) => a.getAttribute('href'))).toEqual([
			'https://x.dev/_a_/*b*/c',
			'https://x.dev/_a_'
		]);
	});

	it('keeps the marks around an address out of it', () => {
		for (const src of ['**https://x.dev/a**', '_https://x.dev/a_', '(**https://x.dev/a**)', '~~https://x.dev/a~~'])
			expect(dom(src).querySelector('a')?.getAttribute('href'), src).toBe('https://x.dev/a');
		expect(dom('https://x.dev/a_').querySelector('a')?.getAttribute('href')).toBe('https://x.dev/a_');
	});

	it('takes a long line of openers in its stride', () => {
		const src = `${'*a _b ~c '.repeat(8000)}`;
		const t = performance.now();
		renderMarkdown(src);
		expect(performance.now() - t).toBeLessThan(1000);
	});
});

describe('lists', () => {
	const shape = (el: Element): unknown =>
		[...el.children]
			.filter((c) => c.matches('ul, ol'))
			.map((l) => [
				l.tagName.toLowerCase(),
				...[...l.children].map((li) => {
					const own = [...li.childNodes].filter((n) => !(n instanceof Element && n.matches('ul, ol')));
					const text = own.map((n) => (n.nodeName === 'BR' ? '/' : n.textContent)).join('');
					const sub = shape(li) as unknown[];
					return sub.length ? [text, sub] : text;
				})
			]);

	it('nests bullets and numbers by their indent', () => {
		expect(shape(dom('- a\n  - b\n    - c\n- d'))).toEqual([['ul', ['• a', [['ul', ['• b', [['ul', '• c']]]]]], '• d']]);
		expect(shape(dom('1. a\n   - b\n2. c'))).toEqual([['ol', ['1. a', [['ul', '• b']]], '2. c']]);
	});

	it('keeps the numbers as typed', () => {
		expect(shape(dom('3. a\n7. b\n1) c'))).toEqual([['ol', '3. a', '7. b', '1) c']]);
	});

	it('hangs indented lines under their item and ends at any other', () => {
		const el = dom('* a\n  more\nnext');
		expect(shape(el)).toEqual([['ul', '• a/more']]);
		expect(el.lastChild?.textContent).toBe('next');
	});

	it('draws boxes, checked or not', () => {
		const el = dom('- [ ] a\n- [x] b');
		expect([...el.querySelectorAll('.md-box')].map((b) => (b as HTMLElement).dataset.done)).toEqual(['false', 'true']);
		expect(el.querySelector('input')).toBeNull();
		expect(el.textContent).not.toContain('[');
	});

	it('closes every list, however deep', () => {
		const el = dom(Array.from({ length: 40 }, (_, i) => `${'  '.repeat(i)}- x`).join('\n'));
		expect(el.querySelectorAll('li')).toHaveLength(40);
		expect(el.children).toHaveLength(1);
	});
});

describe('rules and tables', () => {
	it.each(['---', '***', '___', '- - -'])('draws %s as a rule', (src) => {
		expect(dom(`a\n${src}\nb`).querySelectorAll('hr')).toHaveLength(1);
	});

	it.each([
		['with outer pipes', '| a | *b* |\n|---|:-:|\n| c | d |'],
		['without', 'a | *b*\n---|:-:\nc | d'],
		['with one side open', '| a | *b*\n|---|:-:\n| c | d']
	])('draws a table %s', (_name, src) => {
		const el = dom(`x\n${src}\n\nend`);
		expect([...el.querySelectorAll('th, td')].map((c) => c.textContent)).toEqual(['a', 'b', 'c', 'd']);
		expect(el.querySelector('th em')).not.toBeNull();
		expect(el.lastChild?.textContent).toBe('end');
	});

	it('leaves pipes without a fitting second row as text', () => {
		for (const src of ['a | b\nc | d', 'a | b\n---\nc | d', 'a | b\n---|---|---\nc | d', 'ls | wc'])
			expect(dom(src).querySelector('table'), src).toBeNull();
	});
});

it('escapes HTML in every construct', () => {
	const evil = '<img src=x onerror=alert(1)>';
	for (const src of [`*${evil}*`, `_${evil}_`, `~~${evil}~~`, `1. ${evil}`, `- [ ] ${evil}`, `  - ${evil}`, `a | ${evil}\n---|---\n${evil} | b`])
		for (const own of [true, false]) expect(dom(src, own).querySelector('img'), src).toBeNull();
});
