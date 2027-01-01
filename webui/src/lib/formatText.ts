import { isLetter } from './markdownInline.ts';
import { isMac } from './platform.ts';
import { toggleQuote } from './quoteToggle.ts';

/** What the composer can do to the selected text. */
export type Format = 'bold' | 'italic' | 'strike' | 'code' | 'quote' | 'bullets' | 'numbers';
export type Edit = { text: string; selStart: number; selEnd: number };

type Inline = 'bold' | 'italic' | 'strike' | 'code';
const WRITES: Record<Inline, string> = { bold: '**', italic: '_', strike: '~~', code: '`' };
/** A person's `*x*` is bold. Longest first. */
const READS: [string, Inline][] = [
	['**', 'bold'],
	['__', 'bold'],
	['~~', 'strike'],
	['*', 'bold'],
	['_', 'italic'],
	['~', 'strike'],
	['`', 'code']
];
const MARK = /[*_~`]/;
/** What a line may start with before its words. */
const LINE_START = /^[ \t]*(?:>[ \t]?)*[ \t]*(?:#{1,6}[ \t]+|(?:[-*]|\d{1,3}[.)])[ \t]+(?:\[[ xX]\][ \t]+)?)?/;
const FENCE = /^```[^`]*$/;

const order = (text: string, start: number, end: number): [number, number] => [
	Math.max(0, Math.min(start, end)),
	Math.min(text.length, Math.max(start, end))
];

interface Layer {
	kind: Inline;
	size: number;
	from: number;
	to: number;
}
interface Piece {
	from: number;
	to: number;
	/** Outermost first; `from`/`to` lie outside the marks. */
	layers: Layer[];
}

/** The words of one line and the marks around them, whether those are selected
 *  as well or stand just outside. */
function piece(text: string, from: number, to: number): Piece {
	let [a, b] = [from, to];
	while (a > 0 && MARK.test(text[a - 1])) a--;
	while (b < text.length && MARK.test(text[b])) b++;
	const layers: Layer[] = [];
	for (;;) {
		const hit = READS.find(([m]) => b - a > 2 * m.length && text.startsWith(m, a) && text.endsWith(m, b));
		if (!hit) break;
		const size = hit[0].length;
		layers.push({ kind: hit[1], size, from: a, to: b });
		a += size;
		b -= size;
		if (hit[1] === 'code') break;
	}
	return layers.length ? { from: a, to: b, layers } : { from, to, layers };
}

/** Every pair of marks of `kind` on the line of `p`. */
function spansOf(text: string, p: Piece, kind: Inline): Layer[] {
	const out: Layer[] = [];
	const line = text.lastIndexOf('\n', p.from - 1) + 1;
	const nl = text.indexOf('\n', p.to);
	const written = text.slice(line, nl === -1 ? undefined : nl);
	for (const [m] of READS.filter(([, k]) => k === kind)) {
		const c = `\\${m[0]}`;
		const mark = `\\${[...m].join('\\')}`;
		const span = new RegExp(`(?<!${c})${mark}(?![${c}\\s]).+?(?<![${c}\\s])${mark}(?!${c})`, 'g');
		for (const hit of written.matchAll(span)) {
			const from = line + hit.index;
			out.push({ kind, size: m.length, from, to: from + hit[0].length });
		}
	}
	return out;
}

/** The marks of `kind` on `p`: around it, or around more of its line. */
const layerOf = (text: string, p: Piece, kind: Inline): Layer | undefined =>
	p.layers.find((l) => l.kind === kind) ?? spansOf(text, p, kind).find((l) => l.from < p.from && l.to > p.to);

function pieces(text: string, start: number, end: number): Piece[] {
	const out: Piece[] = [];
	for (let at = start; at < end; ) {
		const nl = text.indexOf('\n', at);
		const stop = nl === -1 || nl > end ? end : nl;
		const line = text.lastIndexOf('\n', at - 1) + 1;
		const lineEnd = nl === -1 ? text.length : nl;
		let from = Math.max(at, line + (LINE_START.exec(text.slice(line, lineEnd))?.[0].length ?? 0));
		let to = stop;
		while (from < to && /\s/.test(text[from])) from++;
		while (to > from && /\s/.test(text[to - 1])) to--;
		if (from < to) out.push(piece(text, from, to));
		at = stop + 1;
	}
	return out;
}

function toggleInline(text: string, start: number, end: number, kind: Inline): Edit {
	const all = pieces(text, start, end).map((p) => ({ ...p, has: layerOf(text, p, kind) }));
	if (!all.length) return { text, selStart: start, selEnd: end };
	const on = all.every((p) => p.has);
	const mark = WRITES[kind];
	const cuts: { at: number; drop: number; put: string }[] = [];
	for (const p of all) {
		if (on && p.has) {
			const { from, to, size } = p.has;
			if (!p.layers.includes(p.has)) [p.from, p.to] = [from + size, to - size];
			cuts.push({ at: from, drop: size, put: '' }, { at: to - size, drop: size, put: '' });
		} else if (!on && !p.has) {
			// A mark inside a word is no mark: the whole word takes it.
			if (!p.layers.length && kind !== 'code') {
				while (p.from > 0 && isLetter(text[p.from - 1]) && isLetter(text[p.from])) p.from--;
				while (p.to < text.length && isLetter(text[p.to]) && isLetter(text[p.to - 1])) p.to++;
			}
			// Around the marks that are there, so a second press finds it first; code
			// goes inside, where other marks would be text.
			const { from, to } = (kind !== 'code' && p.layers[0]) || p;
			const inner = kind === 'code' ? [] : spansOf(text, p, kind).filter((l) => l.from >= p.from && l.to <= p.to);
			cuts.push(
				{ at: from, drop: 0, put: mark },
				...inner.flatMap((l) => [
					{ at: l.from, drop: l.size, put: '' },
					{ at: l.to - l.size, drop: l.size, put: '' }
				]),
				{ at: to, drop: 0, put: mark }
			);
		}
	}
	let out = '';
	let at = 0;
	for (const c of cuts) {
		out += text.slice(at, c.at) + c.put;
		at = c.at + c.drop;
	}
	const shift = (among: typeof cuts) => among.reduce((n, c) => n + c.put.length - c.drop, 0);
	const [first, last] = [all[0].from, all[all.length - 1].to];
	return {
		text: out + text.slice(at),
		selStart: first + shift(cuts.filter((c) => c.at < first || (c.at === first && !c.drop))),
		selEnd: last + shift(cuts.filter((c) => c.at < last))
	};
}

/** The whole lines the selection touches. */
function lineSpan(text: string, start: number, end: number): [number, number] {
	const last = end > start && text[end - 1] === '\n' ? end - 1 : end;
	const nl = text.indexOf('\n', last);
	return [text.lastIndexOf('\n', start - 1) + 1, nl === -1 ? text.length : nl];
}

const ITEM = /^((?:>[ \t]?)*[ \t]*)(?:([-*])[ \t]+|(\d{1,3}[.)])[ \t]+)?/;

const isList = (text: string, start: number, end: number, group: 2 | 3) => {
	const [from, to] = lineSpan(text, start, end);
	const lines = text.slice(from, to).split('\n').filter((l) => l.trim());
	return lines.length > 0 && lines.every((l) => ITEM.exec(l)?.[group] !== undefined);
};

function toggleList(text: string, start: number, end: number, kind: 'bullets' | 'numbers'): Edit {
	const [from, to] = lineSpan(text, start, end);
	const on = isList(text, start, end, kind === 'bullets' ? 2 : 3);
	let n = 0;
	const block = text
		.slice(from, to)
		.split('\n')
		.map((l) => {
			if (!l.trim()) return l;
			const [whole, lead] = ITEM.exec(l) as RegExpExecArray;
			return `${lead}${on ? '' : kind === 'bullets' ? '- ' : `${++n}. `}${l.slice(whole.length)}`;
		})
		.join('\n');
	return { text: text.slice(0, from) + block + text.slice(to), selStart: from, selEnd: from + block.length };
}

/** The fence around the selected lines: selected as well, or on the lines next to them. */
function fence(text: string, start: number, end: number) {
	const [from, to] = lineSpan(text, start, end);
	const lines = text.slice(from, to).split('\n');
	if (lines.length > 2 && FENCE.test(lines[0]) && lines[lines.length - 1] === '```')
		return { from, to, a: from + lines[0].length + 1, b: to - 4 };
	const above = text.lastIndexOf('\n', from - 2) + 1;
	if (from > 0 && FENCE.test(text.slice(above, from - 1)) && /^\n```(?:\n|$)/.test(text.slice(to, to + 5)))
		return { from: above, to: to + 4, a: from, b: to };
	return null;
}

function toggleCode(text: string, start: number, end: number): Edit {
	const at = fence(text, start, end);
	if (at) {
		const body = text.slice(at.a, at.b);
		return {
			text: text.slice(0, at.from) + body + text.slice(at.to),
			selStart: at.from,
			selEnd: at.from + body.length
		};
	}
	if (!text.slice(start, end).trim().includes('\n')) return toggleInline(text, start, end, 'code');
	const [from, to] = lineSpan(text, start, end);
	const body = text.slice(from, to);
	return {
		text: `${text.slice(0, from)}\`\`\`\n${body}\n\`\`\`${text.slice(to)}`,
		selStart: from + 4,
		selEnd: from + 4 + body.length
	};
}

export function applyFormat(kind: Format, text: string, start: number, end: number): Edit {
	const [a, b] = order(text, start, end);
	switch (kind) {
		case 'quote':
			return toggleQuote(text, a, b);
		case 'bullets':
		case 'numbers':
			return toggleList(text, a, b, kind);
		case 'code':
			return toggleCode(text, a, b);
		default:
			return toggleInline(text, a, b, kind);
	}
}

/** The formats the whole selection has already. */
export function formatsAt(text: string, start: number, end: number): ReadonlySet<Format> {
	const [a, b] = order(text, start, end);
	const has = new Set<Format>();
	if (a === b) return has;
	const all = pieces(text, a, b);
	for (const kind of ['bold', 'italic', 'strike', 'code'] as const)
		if (all.length && all.every((p) => layerOf(text, p, kind))) has.add(kind);
	if (fence(text, a, b)) has.add('code');
	const [from, to] = lineSpan(text, a, b);
	const lines = text.slice(from, to).split('\n').filter((l) => l.trim());
	if (lines.length && lines.every((l) => l.startsWith('>'))) has.add('quote');
	if (isList(text, a, b, 2)) has.add('bullets');
	if (isList(text, a, b, 3)) has.add('numbers');
	return has;
}

/** ⌘ on a Mac, Ctrl elsewhere: on a Mac Ctrl+B moves the caret. */
export function formatChord(e: KeyboardEvent): Format | null {
	if (e.altKey || !(isMac() ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey)) return null;
	const key = e.key.toLowerCase();
	if (e.shiftKey) return key === 'x' ? 'strike' : null;
	return key === 'b' ? 'bold' : key === 'i' ? 'italic' : null;
}

/** Writes `next` into the field the way typing does, so that undo takes back
 *  this one step; assigning `value` would empty the browser's undo history.
 *  False when the browser won't: the caller assigns then. */
export function writeAsTyped(el: HTMLTextAreaElement, next: Edit): boolean {
	const now = el.value;
	if (typeof document.execCommand !== 'function' || document.activeElement !== el) return false;
	let from = 0;
	while (from < now.length && from < next.text.length && now[from] === next.text[from]) from++;
	let tail = 0;
	const most = Math.min(now.length, next.text.length) - from;
	while (tail < most && now[now.length - 1 - tail] === next.text[next.text.length - 1 - tail]) tail++;
	const put = next.text.slice(from, next.text.length - tail);
	if (now !== next.text) {
		el.setSelectionRange(from, now.length - tail);
		// Tells the field's own listeners that nobody typed this.
		el.dataset.scripted = '1';
		try {
			document.execCommand(put ? 'insertText' : 'delete', false, put);
		} finally {
			delete el.dataset.scripted;
		}
	}
	if (el.value !== next.text) return false;
	el.setSelectionRange(next.selStart, next.selEnd);
	return true;
}
