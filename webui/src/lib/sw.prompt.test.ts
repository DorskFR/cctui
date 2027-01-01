import { readFileSync } from 'node:fs';
import { describe, expect, it, vi } from 'vitest';

const SOURCE = readFileSync('static/sw.js', 'utf8');
const ORIGIN = 'https://cctui.test';

type Handler = (event: unknown) => void;
type Shown = { title: string; body?: string; silent?: boolean; actions: { action: string }[]; data: Record<string, unknown> };

const PUSH = {
	type: 'show',
	title: 'Approval needed',
	tag: 't1',
	renotify: true,
	data: { url: `${ORIGIN}/sessions/s1` },
	actions: [],
	prompt: { notification: 'n1', session: 's1', request: 'r1' }
};
const WAITS = {
	kind: 'permission',
	session_id: 's1',
	ref_id: 'r1',
	session_label: 'shop',
	title: 'Bash',
	detail: 'git push',
	cut: false
};

function boot(waiting: unknown[] | number, act = 200) {
	const handlers: Record<string, Handler> = {};
	const shown: Shown[] = [];
	const opened: string[] = [];
	const fetch = vi.fn(async (url: string, _init?: RequestInit) => {
		if (url === '/api/v1/waiting')
			return typeof waiting === 'number'
				? new Response('', { status: waiting })
				: Response.json({ items: waiting });
		return new Response('{}', { status: act });
	});
	const self = {
		location: { origin: ORIGIN },
		navigator: { userAgent: 'Chrome/140' },
		clients: { matchAll: async () => [], openWindow: async (url: string) => void opened.push(url) },
		registration: {
			showNotification: async (title: string, o: Omit<Shown, 'title'>) => void shown.push({ title, ...o })
		},
		addEventListener: (type: string, handler: Handler) => (handlers[type] = handler)
	};
	new Function('self', 'caches', 'fetch', SOURCE)(self, {}, fetch);
	const send = async (type: string, event: object) => {
		const waits: Promise<unknown>[] = [];
		handlers[type]({ ...event, waitUntil: (p: Promise<unknown>) => waits.push(p) });
		await Promise.all(waits);
	};
	return {
		shown,
		opened,
		acts: () => fetch.mock.calls.filter(([url]) => url.endsWith('/act')),
		push: () => send('push', { data: { json: () => PUSH } }),
		press: (action: string) =>
			send('notificationclick', { action, notification: { close: () => {}, data: shown[0].data } })
	};
}

describe('service worker prompt notices', () => {
	it('shows the whole command with its buttons and sends the answer with the browser sign-in', async () => {
		const sw = boot([{ ...WAITS, ref_id: 'other' }, WAITS]);
		await sw.push();
		expect(sw.shown[0].body).toBe('shop\nBash: git push');
		expect(sw.shown[0].actions.map((a) => a.action)).toEqual(['allow', 'deny']);

		await sw.press('deny');
		const [url, init] = sw.acts()[0];
		expect(url).toBe('/api/v1/notifications/n1/act');
		expect(init).toMatchObject({ method: 'POST', credentials: 'include' });
		expect(JSON.parse(String(init?.body))).toMatchObject({ action: 'deny' });
		expect(sw.opened).toEqual([]);
	});

	it.each([
		['the command was cut', [{ ...WAITS, cut: true }]],
		['the prompt is gone', []],
		['the browser is signed out', 401]
	])('offers no button when %s', async (_why, waiting) => {
		const sw = boot(waiting);
		await sw.push();
		expect(sw.shown).toHaveLength(1);
		expect(sw.shown[0].title).toBe('Approval needed');
		expect(sw.shown[0].actions).toEqual([]);
		expect(JSON.stringify(sw.shown[0])).not.toContain('git push');
	});

	it('says that a tap came too late, and opens the session only when the answer was lost', async () => {
		const lost = boot([WAITS], 503);
		await lost.push();
		await lost.press('allow');
		expect(lost.opened).toEqual([`${ORIGIN}/sessions/s1`]);
		expect(lost.shown).toHaveLength(1);

		const elsewhere = boot([WAITS], 409);
		await elsewhere.push();
		await elsewhere.press('deny');
		expect(elsewhere.opened).toEqual([]);
		expect(elsewhere.shown[1]).toMatchObject({
			title: '"Deny" did not count',
			body: 'This question was already answered or closed.',
			silent: true,
			data: { url: `${ORIGIN}/sessions/s1` }
		});

		const taken = boot([WAITS]);
		await taken.push();
		await taken.press('allow');
		expect(taken.shown).toHaveLength(1);
	});
});
