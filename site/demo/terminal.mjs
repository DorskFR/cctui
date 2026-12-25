// The terminal client as HTML: runs the `cctui` named by CCTUI_BIN in tmux against the demo stack.
import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { TOKEN, UI, sleep } from './lib.mjs';

const BASE = ['#0f1115', '#f07178', '#5ad6a0', '#f0b354', '#5aa9ff', '#c792ea', '#4fc3e8', '#c8ced9', '#6b7385', '#ff8b92', '#7ee8b8', '#ffd080', '#82c0ff', '#dcb0ff', '#7fdcf5', '#ffffff'];
const escape = (s) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;');

function color(n) {
	if (n < 16) return BASE[n];
	if (n > 231) return `rgb(${Array(3).fill(8 + (n - 232) * 10)})`;
	const part = (v) => (v ? 55 + v * 40 : 0);
	return `rgb(${[Math.floor((n - 16) / 36), Math.floor((n - 16) / 6) % 6, (n - 16) % 6].map(part)})`;
}

function toHtml(ansi) {
	let st = {};
	const apply = (codes) => {
		for (let i = 0; i < codes.length; i++) {
			const c = codes[i];
			if (c === 0) st = {};
			else if (c === 1) st.bold = true;
			else if (c === 2) st.dim = true;
			else if (c === 7) st.swap = true;
			else if (c === 22) st.bold = st.dim = false;
			else if (c === 27) st.swap = false;
			else if (c === 38 || c === 48) {
				const key = c === 38 ? 'fg' : 'bg';
				if (codes[i + 1] === 5) st[key] = color(codes[(i += 2)]);
				else st[key] = `rgb(${codes.slice(i + 2, (i += 4) + 1)})`;
			} else if (c === 39) st.fg = undefined;
			else if (c === 49) st.bg = undefined;
			else if (c >= 30 && c < 38) st.fg = color(c - 30);
			else if (c >= 40 && c < 48) st.bg = color(c - 40);
			else if (c >= 90 && c < 98) st.fg = color(c - 82);
		}
	};
	const span = (text) => {
		const [fg, bg] = st.swap ? [st.bg ?? BASE[0], st.fg ?? BASE[7]] : [st.fg, st.bg];
		return `<span style="${fg ? `color:${fg};` : ''}${bg ? `background:${bg};` : ''}${st.bold ? 'font-weight:700;' : ''}${st.dim ? 'opacity:.65' : ''}">${escape(text)}</span>`;
	};
	const parts = ansi.split(/\x1b\[([\d;]*)m/);
	return parts.map((p, i) => (i % 2 ? apply(p.split(';').map(Number)) ?? '' : p && span(p))).join('');
}

export async function terminal({ columns = 104, rows = 18 } = {}) {
	const home = mkdtempSync(join(tmpdir(), 'cctui-demo-'));
	const tmux = (...args) => execFileSync('tmux', ['-L', 'cctui-demo', '-f', '/dev/null', ...args], { encoding: 'utf8', env: { ...process.env, HOME: home, CCTUI_URL: UI, CCTUI_TOKEN: TOKEN } });
	try {
		tmux('new-session', '-d', '-x', `${columns}`, '-y', `${rows}`, process.env.CCTUI_BIN ?? 'cctui');
		await sleep(5000);
		return `<body style="margin:0;background:${BASE[0]}"><pre id="terminal" style="display:inline-block;margin:0;padding:16px;color:${BASE[7]};font:15px/1.35 'DejaVu Sans Mono',monospace">${toHtml(tmux('capture-pane', '-e', '-p'))}</pre></body>`;
	} finally {
		tmux('kill-server');
		rmSync(home, { recursive: true, force: true });
	}
}
