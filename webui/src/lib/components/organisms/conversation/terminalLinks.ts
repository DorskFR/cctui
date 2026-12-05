import type { ILinkProvider, Terminal } from '@xterm/xterm';

const URL_RE = /https?:\/\/[^\s"'<>`]+/g;
const TRAILING = /[.,;:!?)\]]+$/;

export interface UrlHit {
	url: string;
	from: number;
	to: number;
}

export interface CellRange {
	url: string;
	start: { x: number; y: number };
	end: { x: number; y: number };
}

export function findUrls(text: string): UrlHit[] {
	const hits: UrlHit[] = [];
	for (const m of text.matchAll(URL_RE)) {
		const url = m[0].replace(TRAILING, '');
		if (isOpenableUrl(url)) hits.push({ url, from: m.index, to: m.index + url.length });
	}
	return hits;
}

export function isOpenableUrl(url: string): boolean {
	try {
		const { protocol } = new URL(url);
		return protocol === 'https:' || protocol === 'http:';
	} catch {
		return false;
	}
}

export function openUrl(url: string) {
	if (isOpenableUrl(url)) window.open(url, '_blank', 'noopener,noreferrer');
}

/** `firstRow` and `row` are 1-based, like xterm's link ranges. */
export function rowLinks(rows: string[], cols: number, firstRow: number, row: number): CellRange[] {
	const text = rows.map((r, i) => (i < rows.length - 1 ? r.padEnd(cols).slice(0, cols) : r)).join('');
	const at = (i: number) => ({ x: (i % cols) + 1, y: firstRow + Math.floor(i / cols) });
	const lo = (row - firstRow) * cols;
	const hi = lo + cols;
	return findUrls(text)
		.filter((h) => h.from < hi && h.to > lo)
		.map((h) => ({ url: h.url, start: at(h.from), end: at(h.to - 1) }));
}

function logicalRows(term: Terminal, index: number): { first: number; rows: string[] } {
	const buf = term.buffer.active;
	let first = index;
	while (first > 0 && buf.getLine(first)?.isWrapped) first--;
	let last = index;
	while (buf.getLine(last + 1)?.isWrapped) last++;
	const rows: string[] = [];
	for (let i = first; i <= last; i++) rows.push(buf.getLine(i)?.translateToString(i === last) ?? '');
	return { first, rows };
}

export function logicalLine(term: Terminal, index: number): string {
	return logicalRows(term, index).rows.join('').trimEnd();
}

export function linkProvider(term: Terminal, open: (url: string) => void = openUrl): ILinkProvider {
	return {
		provideLinks(y, callback) {
			const { first, rows } = logicalRows(term, y - 1);
			const links = rowLinks(rows, term.cols, first + 1, y).map((l) => ({
				range: { start: l.start, end: l.end },
				text: l.url,
				activate: () => open(l.url)
			}));
			callback(links.length ? links : undefined);
		}
	};
}

const LONG_PRESS_MS = 550;
const MOVE_SLOP_PX = 10;

export function onLongPress(el: HTMLElement, onpress: (x: number, y: number) => void): () => void {
	let timer: ReturnType<typeof setTimeout> | undefined;
	let origin = { x: 0, y: 0 };
	const cancel = () => {
		clearTimeout(timer);
		timer = undefined;
	};
	const down = (e: PointerEvent) => {
		if (e.pointerType !== 'touch') return;
		cancel();
		origin = { x: e.clientX, y: e.clientY };
		timer = setTimeout(() => {
			timer = undefined;
			onpress(origin.x, origin.y);
		}, LONG_PRESS_MS);
	};
	const move = (e: PointerEvent) => {
		if (timer && Math.hypot(e.clientX - origin.x, e.clientY - origin.y) > MOVE_SLOP_PX) cancel();
	};
	el.addEventListener('pointerdown', down);
	el.addEventListener('pointermove', move);
	el.addEventListener('pointerup', cancel);
	el.addEventListener('pointercancel', cancel);
	return () => {
		cancel();
		el.removeEventListener('pointerdown', down);
		el.removeEventListener('pointermove', move);
		el.removeEventListener('pointerup', cancel);
		el.removeEventListener('pointercancel', cancel);
	};
}

export function rowAt(term: Terminal, screen: Element, clientY: number): number {
	const rect = screen.getBoundingClientRect();
	const row = Math.floor(((clientY - rect.top) / rect.height) * term.rows);
	return term.buffer.active.viewportY + Math.min(Math.max(row, 0), term.rows - 1);
}
