import { readFileSync } from 'node:fs';
import { describe, expect, it, vi } from 'vitest';

const SOURCE = readFileSync('static/sw.js', 'utf8');
const ORIGIN = 'https://cctui.test';
const ASSET = `${ORIGIN}/_app/immutable/chunks/app.js`;

type FakeRequest = { url: string; method: string; mode: string };
type Handler = (event: unknown) => void;

function boot() {
	let version: string | Error = 'v1';
	const handlers: Record<string, Handler> = {};
	const store = new Map<string, Map<string, Response>>();
	const caches = {
		keys: async () => [...store.keys()],
		delete: async (name: string) => store.delete(name),
		open: async (name: string) => {
			const entries = store.get(name) ?? new Map<string, Response>();
			store.set(name, entries);
			return {
				match: async (req: FakeRequest) => entries.get(req.url)?.clone(),
				put: async (req: FakeRequest, res: Response) => void entries.set(req.url, res)
			};
		}
	};
	const fetch = vi.fn(async (input: string | FakeRequest) => {
		const url = typeof input === 'string' ? new URL(input, ORIGIN).href : input.url;
		if (url.endsWith('/_app/version.json')) {
			if (version instanceof Error) throw version;
			return Response.json({ version });
		}
		if (url.includes('/missing')) return new Response('', { status: 404 });
		return new Response(`body of ${url}`);
	});
	const self = {
		location: { origin: ORIGIN },
		navigator: { userAgent: 'Chrome/140' },
		clients: { claim: async () => {} },
		skipWaiting: () => {},
		addEventListener: (type: string, handler: Handler) => {
			handlers[type] = handler;
		}
	};
	new Function('self', 'caches', 'fetch', SOURCE)(self, caches, fetch);

	const dispatch = (type: string, request?: FakeRequest) => {
		const waits: Promise<unknown>[] = [];
		let response: Promise<Response> | undefined;
		handlers[type]({
			request,
			waitUntil: (p: Promise<unknown>) => waits.push(p),
			respondWith: (p: Promise<Response>) => {
				response = p;
			}
		});
		return { settled: Promise.all(waits), response };
	};
	const get = (url: string, init: Partial<FakeRequest> = {}) =>
		dispatch('fetch', { url: new URL(url, ORIGIN).href, method: 'GET', mode: 'cors', ...init });
	const assetFetches = () => fetch.mock.calls.filter(([i]) => typeof i !== 'string' && i.url === ASSET).length;

	return {
		store,
		get,
		assetFetches,
		activate: () => dispatch('activate').settled,
		navigate: () => get('/sessions', { mode: 'navigate' }).settled,
		release: (next: string | Error) => {
			version = next;
		}
	};
}

describe('service worker app-shell cache', () => {
	it('serves a build asset from the release cache after the first fetch', async () => {
		const sw = boot();
		await sw.activate();

		const first = await sw.get(ASSET).response;
		expect(await first?.text()).toBe(`body of ${ASSET}`);
		const second = await sw.get(ASSET).response;
		expect(await second?.text()).toBe(`body of ${ASSET}`);

		expect(sw.assetFetches()).toBe(1);
		expect([...sw.store.keys()]).toEqual(['cctui-shell-v1']);
	});

	it('never answers API calls, pages, unhashed files, other origins or writes', async () => {
		const sw = boot();
		await sw.activate();
		for (const url of [
			'/api/v1/sessions',
			'/api/v1/_app/immutable/x.js',
			'/_app/version.json',
			'/sw.js',
			'/config.js',
			'/manifest.webmanifest',
			'https://elsewhere.test/_app/immutable/x.js'
		]) {
			expect(sw.get(url).response, url).toBeUndefined();
		}
		expect(sw.get(ASSET, { method: 'POST' }).response).toBeUndefined();
		expect(sw.get('/sessions', { mode: 'navigate' }).response).toBeUndefined();
	});

	it('drops the previous release cache once a navigation sees a new version', async () => {
		const sw = boot();
		await sw.activate();
		await sw.get(ASSET).response;

		sw.release('v2');
		await sw.navigate();
		expect([...sw.store.keys()]).toEqual([]);

		await sw.get(ASSET).response;
		expect(sw.assetFetches()).toBe(2);
		expect([...sw.store.keys()]).toEqual(['cctui-shell-v2']);
	});

	it('keeps the cache it has when the version check fails', async () => {
		const sw = boot();
		await sw.activate();
		await sw.get(ASSET).response;

		sw.release(new Error('offline'));
		await sw.navigate();
		await sw.get(ASSET).response;

		expect(sw.assetFetches()).toBe(1);
		expect([...sw.store.keys()]).toEqual(['cctui-shell-v1']);
	});

	it('does not cache a failed asset response', async () => {
		const sw = boot();
		await sw.activate();
		const res = await sw.get('/_app/immutable/missing.js').response;
		expect(res?.status).toBe(404);
		expect(sw.store.get('cctui-shell-v1')?.size ?? 0).toBe(0);
	});

	it('passes assets through until a version is known', async () => {
		const sw = boot();
		sw.release(new Error('offline'));
		await sw.activate();
		await sw.get(ASSET).response;
		expect(sw.store.size).toBe(0);
	});
});
