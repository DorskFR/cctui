import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { fakeCaches } from '../routes/share/share.fixture';
import { readShare, takeSharedFiles } from '../routes/share/share.logic';

const SOURCE = readFileSync('static/sw.js', 'utf8');
const ORIGIN = 'https://cctui.test';

type Handler = (event: unknown) => void;

function boot() {
	const handlers: Record<string, Handler> = {};
	const { caches } = fakeCaches();
	const self = {
		location: { origin: ORIGIN },
		navigator: { userAgent: 'Chrome/140' },
		clients: { claim: async () => {} },
		skipWaiting: () => {},
		addEventListener: (type: string, handler: Handler) => {
			handlers[type] = handler;
		}
	};
	const fetch = async () => new Response('network');
	new Function('self', 'caches', 'fetch', SOURCE)(self, caches, fetch);

	const send = (request: Request) => {
		let response: Promise<Response> | undefined;
		handlers.fetch({
			request,
			waitUntil: () => {},
			respondWith: (p: Promise<Response>) => {
				response = p;
			}
		});
		return response;
	};
	return { caches, send };
}

const share = (form: FormData, path = '/share') => new Request(`${ORIGIN}${path}`, { method: 'POST', body: form });

describe('service worker share target', () => {
	it('turns a text/link share into a GET of the share route', async () => {
		const sw = boot();
		const form = new FormData();
		form.set('title', 'Flaky');
		form.set('text', 'see https://x.test/1');
		form.set('url', 'https://x.test/1');
		form.set('ignored', 'nope');

		const res = await sw.send(share(form));
		expect(res?.status).toBe(303);
		const to = new URL(res?.headers.get('location') ?? '');
		expect(to.origin + to.pathname).toBe(`${ORIGIN}/share`);
		expect(to.searchParams.has('ignored')).toBe(false);
		expect(to.searchParams.has('files')).toBe(false);
		expect(readShare(to.searchParams).prompt).toBe('Flaky\n\nsee https://x.test/1');
	});

	it('stashes shared files for the page to take once', async () => {
		const sw = boot();
		const form = new FormData();
		form.append('files', new File(['png bytes'], 'shot.png', { type: 'image/png' }));
		form.append('files', new File(['# notes'], 'notes 1.md', { type: 'text/markdown' }));
		form.append('files', new File([], 'empty.txt'));

		const res = await sw.send(share(form));
		const to = new URL(res?.headers.get('location') ?? '');
		const { stash, prompt } = readShare(to.searchParams);
		expect(prompt).toBe('');
		expect(stash).not.toBeNull();

		const files = await takeSharedFiles(stash ?? '', sw.caches);
		expect(files.map((f) => [f.name, f.type])).toEqual([
			['shot.png', 'image/png'],
			['notes 1.md', 'text/markdown']
		]);
		expect(await files[1].text()).toBe('# notes');
		expect(await takeSharedFiles(stash ?? '', sw.caches)).toEqual([]);
	});

	it('a new share replaces a stash nobody took', async () => {
		const sw = boot();
		const first = new FormData();
		first.append('files', new File(['old'], 'old.txt'));
		const stale = readShare(new URL((await sw.send(share(first)))?.headers.get('location') ?? '').searchParams).stash;
		const next = new FormData();
		next.append('files', new File(['new'], 'new.txt'));
		await sw.send(share(next));
		expect(await takeSharedFiles(stale ?? '', sw.caches)).toEqual([]);
	});

	it('leaves other POSTs and the share route GET to the network', () => {
		const sw = boot();
		expect(sw.send(share(new FormData(), '/api/v1/sessions'))).toBeUndefined();
		expect(sw.send(new Request(`${ORIGIN}/share?text=hi`))).toBeUndefined();
	});
});
