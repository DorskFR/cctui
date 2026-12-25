import type { ILinkProvider, Terminal } from '@xterm/xterm';

const URL_RE = /https?:\/\/[^\s"'<>`]+/g;
const OPENS: Record<string, string> = { ')': '(', ']': '[' };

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

/** Without the punctuation of the sentence around it; a bracket the URL opened
 *  itself stays. */
function withoutTrailing(url: string): string {
	const last = url.slice(-1);
	const open = OPENS[last];
	const own = open
		? url.split(last).length <= url.split(open).length
		: !['.', ',', ';', ':', '!', '?'].includes(last);
	return own ? url : withoutTrailing(url.slice(0, -1));
}

export function findUrls(text: string): UrlHit[] {
	const hits: UrlHit[] = [];
	for (const m of text.matchAll(URL_RE)) {
		const url = withoutTrailing(m[0]);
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

/** `rows` hold the text of each cell, empty for the second half of a wide one.
 *  `firstRow` and `row` are 1-based, like xterm's link ranges. */
export function rowLinks(rows: Iterable<string>[], cols: number, firstRow: number, row: number): CellRange[] {
	let text = '';
	const cellOf: number[] = [];
	rows.forEach((r, i) => {
		const cells = [...r].slice(0, cols);
		while (i < rows.length - 1 && cells.length < cols) cells.push(' ');
		cells.forEach((cell, x) => {
			text += cell;
			for (let unit = 0; unit < cell.length; unit++) cellOf.push(i * cols + x);
		});
	});
	const at = (i: number) => ({ x: (cellOf[i] % cols) + 1, y: firstRow + Math.floor(cellOf[i] / cols) });
	const lo = (row - firstRow) * cols;
	const hi = lo + cols;
	return findUrls(text)
		.filter((h) => cellOf[h.from] < hi && cellOf[h.to - 1] >= lo)
		.map((h) => ({ url: h.url, start: at(h.from), end: at(h.to - 1) }));
}

function logicalRows(term: Terminal, index: number): { first: number; last: number } {
	const buf = term.buffer.active;
	let first = index;
	while (first > 0 && buf.getLine(first)?.isWrapped) first--;
	let last = index;
	while (buf.getLine(last + 1)?.isWrapped) last++;
	return { first, last };
}

function cells(term: Terminal, index: number): string[] {
	const line = term.buffer.active.getLine(index);
	return Array.from({ length: term.cols }, (_, x) => {
		const cell = line?.getCell(x);
		return cell?.getWidth() === 0 ? '' : cell?.getChars() || ' ';
	});
}

export function logicalLine(term: Terminal, index: number): string {
	const { first, last } = logicalRows(term, index);
	let text = '';
	for (let i = first; i <= last; i++) text += term.buffer.active.getLine(i)?.translateToString(i === last) ?? '';
	return text.trimEnd();
}

export function linkProvider(term: Terminal, open: (url: string) => void = openUrl): ILinkProvider {
	return {
		provideLinks(y, callback) {
			const { first, last } = logicalRows(term, y - 1);
			const rows = Array.from({ length: last - first + 1 }, (_, i) => cells(term, first + i));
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
