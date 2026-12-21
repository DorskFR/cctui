// @vitest-environment happy-dom
import { describe, expect, it } from 'vitest';
import { renderMarkdown } from './markdown';

const URL_SPAN = 'https://login.example.test/authorize?response_type=code&client_id=abc&code_challenge=x_y-z';

function mountHtml(html: string): HTMLElement {
	const el = document.createElement('div');
	el.className = 'bubble';
	el.innerHTML = html;
	return el;
}

// What the delegated `.md-copy` listener copies (src/lib/codecopy.ts).
const copied = (btn: Element) => btn.closest('.md-pre-wrap')?.querySelector('code')?.textContent ?? '';

describe('<unredacted> spans', () => {
	it('renders a URL span as one link card without the tags', () => {
		const el = mountHtml(renderMarkdown(`Sign in here:\n<unredacted>\n${URL_SPAN}\n</unredacted>\nthen come back.`));
		expect(el.textContent).not.toMatch(/unredacted>/i);
		expect(el.innerHTML).not.toContain('&lt;unredacted');
		const cards = el.querySelectorAll('[data-unredacted="url"]');
		expect(cards.length).toBe(1);
		const links = cards[0].querySelectorAll('a');
		expect(links.length).toBe(1);
		const open = links[0];
		expect(open.getAttribute('href')).toBe(URL_SPAN);
		expect(open.getAttribute('target')).toBe('_blank');
		expect(open.getAttribute('rel')).toContain('noopener');
		expect(cards[0].querySelector('.md-unredacted-host')?.textContent).toBe('login.example.test');
		expect(el.querySelectorAll('a[href]').length).toBe(1);
	});

	it('copies the exact URL', () => {
		const el = mountHtml(renderMarkdown(`<unredacted>${URL_SPAN}</unredacted>`));
		const btn = el.querySelector('[data-unredacted="url"] .md-copy');
		expect(btn).not.toBeNull();
		expect(copied(btn as Element)).toBe(URL_SPAN);
	});

	it('marks a non-URL span and copies its text verbatim', () => {
		const raw = 'token-ish value  with  spaces\nand a second line & <angle>';
		const el = mountHtml(renderMarkdown(`before <unredacted>${raw}</unredacted> after`));
		const block = el.querySelector('[data-unredacted="text"]');
		expect(block).not.toBeNull();
		expect(block?.querySelector('.md-unredacted-mark')).not.toBeNull();
		expect(block?.querySelector('a')).toBeNull();
		expect(copied(block?.querySelector('.md-copy') as Element)).toBe(raw);
		expect(el.textContent).not.toMatch(/unredacted>/i);
	});

	it('renders a non-URL value inline, inside its sentence', () => {
		const el = mountHtml(renderMarkdown('Your code is <unredacted>4821-XQ</unredacted> and it expires soon.'));
		const span = el.querySelector('[data-unredacted="text"]') as HTMLElement;
		expect(span.tagName).toBe('SPAN');
		expect(span.parentElement).toBe(el);
		expect(span.querySelector('div, figure, pre, p, br')).toBeNull();
		expect(span.querySelector('code')?.textContent).toBe('4821-XQ');
		expect(span.querySelector('button.md-copy')).not.toBeNull();
		expect(el.querySelector('div, figure, pre, br')).toBeNull();
		expect(el.textContent?.replace(/\s+/g, ' ')).toMatch(/^Your code is .*4821-XQ and it expires soon\.$/);
	});

	it('keeps the URL card a block', () => {
		const card = mountHtml(renderMarkdown(`<unredacted>${URL_SPAN}</unredacted>`)).querySelector('[data-unredacted="url"]');
		expect(card?.tagName).toBe('DIV');
	});

	it('matches the tags case-insensitively', () => {
		const el = mountHtml(renderMarkdown(`<UNREDACTED>${URL_SPAN}</Unredacted>`));
		expect(el.querySelectorAll('[data-unredacted="url"]').length).toBe(1);
	});

	it('keeps a span inside inline code literal', () => {
		const html = renderMarkdown('wrap it as `<unredacted>secret</unredacted>` to opt out');
		const el = mountHtml(html);
		expect(el.querySelector('[data-unredacted]')).toBeNull();
		expect(el.querySelector('code.md-code')?.textContent).toBe('<unredacted>secret</unredacted>');
	});

	it('keeps a span inside a fenced code block literal', () => {
		const el = mountHtml(renderMarkdown('```\n<unredacted>secret</unredacted>\n```'));
		expect(el.querySelector('[data-unredacted]')).toBeNull();
		expect(el.querySelector('pre code')?.textContent).toContain('<unredacted>secret</unredacted>');
	});

	it('leaves an unclosed tag as plain text', () => {
		const el = mountHtml(renderMarkdown('<unredacted>dangling'));
		expect(el.querySelector('[data-unredacted]')).toBeNull();
		expect(el.textContent).toContain('<unredacted>dangling');
	});

	it('does not link a URL that would break out of the attribute', () => {
		const el = mountHtml(renderMarkdown('<unredacted>https://x.example.test/" onmouseover="alert(1)</unredacted>'));
		expect(el.querySelector('[data-unredacted="url"]')).toBeNull();
		expect(el.querySelector('[onmouseover]')).toBeNull();
	});
});
