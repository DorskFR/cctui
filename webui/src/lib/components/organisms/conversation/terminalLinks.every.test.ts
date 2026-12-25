// @vitest-environment happy-dom
import { Terminal } from '@xterm/xterm';
import { afterAll, expect, it, vi } from 'vitest';
import { findUrls, isOpenableUrl, linkProvider, logicalLine, onLongPress, openUrl, rowAt, rowLinks } from './terminalLinks';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 5) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

const U = 'https://a.jp/x';

// A link ends where the sentence goes on: its punctuation and a bracket the link did not open are
// not part of it, one it opened is. Every tail of up to four of nine signs, inside a text.
it('finds the links of a text', () => {
	const signs = ['.', ',', '?', '(', ')', '[', ']', '/', 'é'];
	const walk = (tail: string) => {
		const stays = (end: string) => {
			const last = end.at(-1) ?? '/';
			const count = (c: string) => [...end].filter((x) => x === c).length;
			return last === ')' ? count('(') >= count(')') : last === ']' ? count('[') >= count(']') : !'.,?'.includes(last);
		};
		let end = tail;
		while (!stays(end)) end = end.slice(0, -1);
		same(tail, findUrls(`go ${U}${tail} "${U}"`), [
			{ url: U + end, from: 3, to: 3 + U.length + end.length },
			{ url: U, from: 5 + U.length + tail.length, to: 5 + 2 * U.length + tail.length }
		]);
		if (tail.length < 4) for (const s of signs) walk(tail + s);
	};
	walk('');
	for (const text of ['', 'a.jp/x', 'ftp://a.jp', 'https://', 'http://.', 'javascript:x']) same(text, findUrls(text), []);
	settle();
});

// Only http and https open, in a window that knows nothing of this one.
it('opens web links only', () => {
	const open = vi.spyOn(window, 'open').mockReturnValue(null);
	for (const [url, ok] of [[U, true], ['http://a', true], ['HTTPS://a', true], ['javascript:x', false], ['file:///x', false], ['x', false], ['', false]] as const) {
		same(url, isOpenableUrl(url), ok);
		open.mockClear();
		openUrl(url);
		same(url, open.mock.calls, ok ? [[url, '_blank', 'noopener,noreferrer']] : []);
	}
	settle();
});

// A link is found on every row it touches, from its first cell to its last, wherever it stands on the
// line and also after wide characters, which take two cells. The real terminal, eight texts before
// the link, widths from 6 to 24 cells, and one text after it.
it('places a link on the cells of a wrapped line', async () => {
	for (let cols = 6; cols <= 24; cols += 3)
		for (const before of ['', ' ', 'ab ', 'see at ', '日 ', '日本 ', 'a日本語 ', '日本語日本 ']) {
			const term = new Terminal({ cols, rows: 12, allowProposedApi: true });
			await new Promise<void>((done) => term.write(`top\r\n${before}${U} z\r\nend ${U}`, done));
			const buffer = term.buffer.active;
			const cells: [number, number][] = [];
			for (let y = 1; y < 12 && buffer.getLine(y)?.translateToString(true) !== undefined; y++) {
				if (y > 1 && !buffer.getLine(y)?.isWrapped) break;
				for (let x = 0; x < cols; x++) if (/[!-~]/.test(buffer.getLine(y)?.getCell(x)?.getChars() ?? '')) cells.push([x + 1, y + 1]);
			}
			const own = cells.slice(cells.length - 1 - U.length, -1);
			const [first, last] = [own[0], own[U.length - 1]];
			const bottom = Math.max(...cells.map(([, y]) => y));
			const opened: string[] = [];
			for (let y = 1; y <= bottom; y++) {
				linkProvider(term, (url) => opened.push(url)).provideLinks(y, (links) => {
					const on = y >= first[1] && y <= last[1];
					same([cols, before, y], links?.map((l) => [l.text, l.range.start.x, l.range.start.y, l.range.end.x, l.range.end.y]), on ? [[U, ...first, ...last]] : undefined);
					links?.[0].activate({} as MouseEvent, '');
				});
				if (y > 1 && y <= last[1]) same([cols, before, y], logicalLine(term, y - 1).replaceAll(' ', ''), `${before}${U}z`.replaceAll(' ', ''));
			}
			same([cols, before], new Set(opened).size, 1);
			term.dispose();
		}
	same('short rows', rowLinks(['https://a', 'b'], 12, 1, 1), [{ url: 'https://a', start: { x: 1, y: 1 }, end: { x: 9, y: 1 } }]);
	settle();
});

// A touch held for 550 ms counts where it began; lifting, leaving, a move of more than 10 px, a new
// touch or taking the listener away ends it, and a mouse never counts. Every history of four steps.
it('knows a long press', () => {
	vi.useFakeTimers();
	const el = document.createElement('div');
	const at = (type: string, x: number, pointerType = 'touch') => el.dispatchEvent(Object.assign(new Event(type), { clientX: x, clientY: 0, pointerType }));
	let pressed: number[] = [];
	const steps: Record<string, () => void> = {
		touch: () => at('pointerdown', 100), 'touch elsewhere': () => at('pointerdown', 200), mouse: () => at('pointerdown', 100, 'mouse'),
		'slip 10': () => at('pointermove', 110), 'slip 11': () => at('pointermove', 111), up: () => at('pointerup', 0), cancel: () => at('pointercancel', 0),
		'549 ms': () => vi.advanceTimersByTime(549), '1 ms': () => vi.advanceTimersByTime(1)
	};
	const names = Object.keys(steps);
	for (let n = 0; n < names.length ** 4; n++) {
		const history = [0, 1, 2, 3].map((i) => names[Math.floor(n / names.length ** i) % names.length]);
		pressed = [];
		const want: number[] = [];
		let held: { at: number; ms: number } | null = null;
		const off = onLongPress(el, (x) => pressed.push(x));
		for (const name of history) {
			steps[name]();
			if (name === 'touch') held = { at: 100, ms: 0 };
			else if (name === 'touch elsewhere') held = { at: 200, ms: 0 };
			else if (name === 'up' || name === 'cancel') held = null;
			else if (name.startsWith('slip') && held && Math.abs(held.at - (name === 'slip 10' ? 110 : 111)) > 10) held = null;
			else if (name.endsWith('ms') && held) {
				held.ms += Number.parseInt(name, 10);
				if (held.ms >= 550) {
					want.push(held.at);
					held = null;
				}
			}
		}
		off();
		vi.advanceTimersByTime(600);
		same(history, pressed, want);
	}
	vi.useRealTimers();
	const term = { rows: 10, buffer: { active: { viewportY: 5 } } } as unknown as Terminal;
	const screen = { getBoundingClientRect: () => ({ top: 100, height: 200 }) } as unknown as Element;
	for (const [y, row] of [[0, 5], [100, 5], [119, 5], [120, 6], [299, 14], [300, 14], [999, 14]]) same(y, rowAt(term, screen, y), row);
	settle();
});
