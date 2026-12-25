import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { fakeCaches } from '../routes/share/share.fixture';
import { NOTHING_STASHED, promptOf, readShare, readStash } from '../routes/share/share.logic';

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

const post = (sw: ReturnType<typeof boot>, form: FormData) => arrive(sw, share(form));
async function arrive(sw: ReturnType<typeof boot>, request: Request) {
	const res = await sw.send(request);
	expect(res?.status).toBe(303);
	const to = new URL(res?.headers.get('location') ?? '');
	const shared = readShare(to.searchParams);
	const stashed = (shared.stash && (await readStash(shared.stash, sw.caches))) || NOTHING_STASHED;
	return { to, shared, stashed, prompt: promptOf(shared, stashed) };
}
/** What a form of any site, or the system's share menu, sends. */
const navigation = (form: FormData) =>
	({ method: 'POST', url: `${ORIGIN}/share`, mode: 'navigate', formData: async () => form }) as unknown as Request;
const withFile = (name: string) => {
	const form = new FormData();
	form.append('files', new File([name], name));
	return form;
};

describe('service worker share target', () => {
	it('turns a text/link share into a GET of the share route', async () => {
		const form = new FormData();
		form.set('title', 'Flaky');
		form.set('text', 'see https://x.test/1');
		form.set('url', 'https://x.test/1');
		form.set('ignored', 'nope');

		const { to, shared, prompt } = await post(boot(), form);
		expect(to.origin + to.pathname).toBe(`${ORIGIN}/share`);
		expect(to.searchParams.has('ignored')).toBe(false);
		expect(shared.stash).toBeNull();
		expect(prompt).toBe('Flaky\n\nsee https://x.test/1');
	});

	it('stashes shared files for the page', async () => {
		const form = new FormData();
		form.append('files', new File(['png bytes'], 'shot.png', { type: 'image/png' }));
		form.append('files', new File(['# notes'], 'notes 1.md', { type: 'text/markdown' }));
		form.append('files', new File([], 'empty.txt'));

		const { stashed, prompt } = await post(boot(), form);
		expect(prompt).toBe('');
		expect(stashed.files.map((f) => [f.name, f.type])).toEqual([
			['shot.png', 'image/png'],
			['notes 1.md', 'text/markdown']
		]);
		expect(await stashed.files[1].text()).toBe('# notes');
	});

	it('keeps long text out of the address, and it stays text', async () => {
		const long = '長い文章'.repeat(2000);
		const form = new FormData();
		form.set('title', 'Notes');
		form.set('text', long);
		const { to, stashed, prompt } = await post(boot(), form);
		expect(to.href.length).toBeLessThan(200);
		expect(stashed.files).toEqual([]);
		expect(prompt).toBe(`Notes\n\n${long}`);
	});

	it('takes the session from our own page only, never from a form of another site', async () => {
		const form = new FormData();
		form.set('text', 'hi');
		form.set('target', 'abc-123');
		expect((await post(boot(), form)).stashed.target).toBe('abc-123');
		const foreign = await arrive(boot(), navigation(form));
		expect([foreign.stashed.target, foreign.to.search]).toEqual([null, '?text=hi']);
	});

	it('a new share leaves the one before it, and only the last few are kept', async () => {
		const sw = boot();
		const ids: string[] = [];
		for (const name of ['1', '2', '3', '4']) {
			ids.push((await post(sw, withFile(name))).shared.stash ?? '');
			await new Promise((r) => setTimeout(r, 2));
		}
		const left = await Promise.all(ids.map(async (id) => (await readStash(id, sw.caches))?.files[0].name));
		expect(left).toEqual([undefined, '2', '3', '4']);
	});

	it('says so when the device keeps nothing', async () => {
		const sw = boot();
		sw.caches.open = async () => {
			throw new Error('disk full');
		};
		expect((await post(sw, withFile('a'))).shared.lost).toBe(true);
	});

	it('leaves other POSTs and the share route GET to the network', () => {
		const sw = boot();
		expect(sw.send(share(new FormData(), '/api/v1/sessions'))).toBeUndefined();
		expect(sw.send(new Request(`${ORIGIN}/share?text=hi`))).toBeUndefined();
	});
});
