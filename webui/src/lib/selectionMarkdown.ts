/**
 * The way back from what `renderMarkdown` draws to the Markdown it came from, for
 * the part of a message that is selected. A mark that belongs to a whole line
 * (heading, bullet, number, quote) comes along only when the line's start is
 * selected: half a line gives half a line.
 */

/** The selected part of `bubble`, or null when the selection isn't inside it. */
export function selectedRange(bubble: Element | null, sel = window.getSelection?.()): Range | null {
	if (!bubble || !sel || sel.isCollapsed || sel.rangeCount === 0) return null;
	const range = sel.getRangeAt(0).cloneRange();
	if (!bubble.contains(range.startContainer)) return null;
	if (!bubble.contains(range.endContainer)) {
		// A triple click selects up to the start of whatever follows the line.
		const beyond = document.createRange();
		beyond.setStart(bubble, bubble.childNodes.length);
		beyond.setEnd(range.endContainer, range.endOffset);
		if (beyond.toString().trim()) return null;
		range.setEnd(bubble, bubble.childNodes.length);
	}
	return range.toString().trim() ? range : null;
}

export function bubbleMarkdown(bubble: Element | null, sel?: Selection | null): string | null {
	const range = selectedRange(bubble, sel ?? undefined);
	return bubble && range ? rangeMarkdown(bubble, range) || null : null;
}

export function rangeMarkdown(root: Element, range: Range): string {
	const w = new Walk(range);
	const md = root.matches('pre') ? w.code(root, '') : w.children(root);
	return md.replace(/^\n+|\s+$/g, '');
}

const MARKS: Record<string, string> = { STRONG: '**', B: '**', EM: '_', I: '_', DEL: '~~', S: '~~' };

const ALIGN: Record<string, string> = { center: ':-:', right: '--:', left: ':--' };

/** What stands between a block and the text after it. `soft`: the page has a
 *  break there already. `apart`: a blank line, without which other Markdown
 *  readers take a table or a second list for more of the block before. */
type After = 'line' | 'soft' | 'apart';

/** Collects pieces, keeping blocks on lines of their own. */
class Lines {
	text = '';
	#due: After | null = null;
	add(s: string): undefined {
		if (!s) return;
		const own = /^\n*/.exec(s)?.[0].length ?? 0;
		const want = this.#due === 'apart' ? Math.max(0, 2 - own) : this.#due === 'soft' ? Number(own === 0) : Number(this.#due === 'line');
		this.text += '\n'.repeat(want) + s;
		this.#due = null;
	}
	block(s: string, after: After = 'line', before: 'line' | 'apart' = 'line'): undefined {
		if (!s) return;
		if (this.#due !== 'apart' && this.text) {
			const has = this.#due ? 1 : (/\n*$/.exec(this.text)?.[0].length ?? 0);
			const more = '\n'.repeat(Math.max(0, (before === 'apart' ? 2 : 1) - has));
			this.text += (this.#due ? '\n' : '') + more;
			this.#due = null;
		}
		this.add(s);
		this.#due = after;
	}
}

class Walk {
	#range: Range;
	constructor(range: Range) {
		this.#range = range;
	}

	children(el: Element, skip?: Element | null): string {
		const out = new Lines();
		for (const n of el.childNodes) {
			if (n === skip || !this.#range.intersectsNode(n)) continue;
			if (n instanceof Text) out.add(this.#cut(n));
			else if (n instanceof HTMLElement) this.#element(n, out);
		}
		return out.text;
	}

	#cut(n: Text): string {
		const { startContainer, startOffset, endContainer, endOffset } = this.#range;
		return n.data.slice(startContainer === n ? startOffset : 0, endContainer === n ? endOffset : undefined);
	}

	#element(el: HTMLElement, out: Lines): undefined {
		const mark = MARKS[el.tagName];
		if (mark) return out.add(wrap(this.children(el), mark));
		switch (el.tagName) {
			case 'BR':
				return out.add('\n');
			case 'BUTTON':
			case 'SVG':
				return;
			case 'IMG':
				return out.add(imageMarkdown(el as HTMLImageElement));
			case 'A':
				return out.add(this.#link(el as HTMLAnchorElement));
			case 'CODE':
				return out.add(wrap(this.children(el), '`'));
			case 'HR':
				return out.block('---', 'apart', 'apart');
			case 'UL':
			case 'OL':
				return out.block(this.#list(el), el.parentElement?.matches('li') ? 'line' : 'apart');
			case 'TABLE':
				return out.block(this.#table(el), 'apart', 'apart');
			case 'BLOCKQUOTE':
				return out.block(this.#quote(el));
		}
		if (el.matches('[data-unredacted]')) {
			const code = el.querySelector('code');
			return out.add(code ? `<unredacted>${code.textContent}</unredacted>` : '');
		}
		if (el.matches('.md-pre-wrap')) {
			const pre = el.querySelector('pre');
			return out.block(pre ? this.code(pre, pre.dataset.lang ?? '') : '', 'soft');
		}
		if (el.matches('.md-run')) return;
		if (el.matches('.md-redacted')) return out.add('[REDACTED:user]');
		if (el.matches('.md-h')) {
			const text = this.children(el);
			const level = '#'.repeat(Number(el.dataset.level ?? 1));
			return out.add(text && this.#fromStart(el) ? `${level} ${text}` : text);
		}
		out.add(this.children(el));
	}

	/** Whether the first words of `el` are selected, its bullet aside. */
	#fromStart(el: Element): boolean {
		const walk = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
		for (let n = walk.nextNode() as Text | null; n; n = walk.nextNode() as Text | null) {
			if (n.parentElement?.closest('.md-mark')) continue;
			const first = n.data.search(/\S/);
			if (first !== -1) return this.#range.comparePoint(n, first) === 0;
		}
		return true;
	}

	code(pre: Element, lang: string): string {
		const text = this.children(pre.querySelector(':scope > code') ?? pre).replace(/^\n+|\n+$/g, '');
		const whole = text === (pre.textContent ?? '').replace(/^\n+|\n+$/g, '');
		return whole || text.includes('\n') ? `\`\`\`${lang}\n${text}\n\`\`\`` : text;
	}

	#link(a: HTMLAnchorElement): string {
		const text = this.children(a);
		const href = a.getAttribute('href') ?? '';
		if (!text || a.matches('.md-file') || a.textContent === href) return text;
		return `[${text}](${href})`;
	}

	#list(list: Element): string {
		const out: string[] = [];
		for (const li of list.children) {
			if (!this.#range.intersectsNode(li)) continue;
			const mark = li.querySelector(':scope > .md-mark');
			const text = this.children(li, mark).replace(/^ /, '');
			if (!text.trim()) continue;
			const own = this.#fromStart(li);
			// Only what hangs below the item is selected, or the end of its line.
			if (!own) {
				out.push(text.replace(/^\n+/, ''));
				continue;
			}
			const sign = mark?.textContent?.trim() ?? '•';
			const box = mark?.matches('.md-box') ? `[${(mark as HTMLElement).dataset.done === 'true' ? 'x' : ' '}] ` : '';
			const lead = `${box || sign === '•' ? '-' : sign} `;
			const gap = out.length && li.matches('.md-gap') ? '\n' : '';
			out.push(`${gap}${lead}${box}${text.replace(/\n(?=[^\n])/g, `\n${' '.repeat(lead.length)}`)}`);
		}
		return out.join('\n');
	}

	#quote(el: Element): string {
		const text = this.children(el).replace(/^\n+|\s+$/g, '');
		if (!text || (!text.includes('\n') && !this.#fromStart(el))) return text;
		return text
			.split('\n')
			.map((l) => (l ? `> ${l}` : '>'))
			.join('\n');
	}

	#table(table: Element): string {
		const cell = (c: Element) => this.children(c).replace(/\n/g, ' ').replace(/\|/g, '\\|');
		const rows = [...table.querySelectorAll('tr')].filter((r) => this.#range.intersectsNode(r));
		const cells = rows.flatMap((r) => [...r.children]).filter((c) => this.#range.intersectsNode(c) && cell(c));
		if (cells.length < 2) return cells[0] ? this.children(cells[0]) : '';
		const head = table.querySelector('thead tr');
		const line = (texts: string[]) => `| ${texts.join(' | ')} |`;
		const whole = document.createRange();
		if (head) whole.selectNodeContents(head);
		const names = head ? [...head.children].map((c) => new Walk(whole).children(c).replace(/\|/g, '\\|')) : [];
		const rule = head
			? [...head.children].map((c) => ALIGN[(c as HTMLElement).style.textAlign] ?? '---')
			: [];
		const body = rows.filter((r) => r !== head).map((r) => line([...r.children].map(cell)));
		return [line(names), `|${rule.join('|')}|`, ...body].join('\n');
	}
}

/** Spaces at the ends stay outside the marks, where the marks still count. */
function wrap(text: string, mark: string): string {
	const [, before = '', core = '', after = ''] = /^(\s*)([\s\S]*?)(\s*)$/.exec(text) ?? [];
	return core ? `${before}${mark}${core}${mark}${after}` : text;
}

function imageMarkdown(img: HTMLImageElement): string {
	const at = /^\/api\/v1\/sessions\/([^/]+)\/images\/([^/]+)$/.exec(img.getAttribute('src') ?? '');
	return at ? `![${img.alt}](cctui-img://${decodeURIComponent(at[1])}/${decodeURIComponent(at[2])})` : '';
}
