import { readFileSync } from 'node:fs';
import { describe, expect, it, vi } from 'vitest';

const SOURCE = readFileSync('static/sw.js', 'utf8');
const ORIGIN = 'https://cctui.test';
const ASSET = `${ORIGIN}/_app/immutable/chunks/app.js`;

type FakeRequest = { url: string; method: string; mode: string };
type Handler = (event: unknown) => void;
const urlOf = (r: FakeRequest | string) => (typeof r === 'string' ? new URL(r, ORIGIN).href : r.url);
const PAGE = `${ORIGIN}/__shell/page`;

const versions = (sw: ReturnType<typeof boot>) => [...sw.store.keys()].filter((k) => k !== 'cctui-config');

function boot() {
	let version: string | Error = 'v1';
	let files: string[] = [ASSET];
	let windows = 1;
	const stalled = new Set<string>();
	const posted: { type: string; version: string }[] = [];
	const handlers: Record<string, Handler> = {};
	const store = new Map<string, Map<string, Response>>();
	const caches = {
		keys: async () => [...store.keys()],
		delete: async (name: string) => store.delete(name),
		open: async (name: string) => {
			const entries = store.get(name) ?? new Map<string, Response>();
			store.set(name, entries);
			return {
				match: async (req: FakeRequest | string) => entries.get(urlOf(req))?.clone(),
				put: async (req: FakeRequest | string, res: Response) => void entries.set(urlOf(req), res)
			};
		}
	};
	const fetch = vi.fn(async (input: string | FakeRequest) => {
		const url = urlOf(input);
		if (stalled.has(new URL(url).pathname)) return new Promise<Response>(() => {});
		if (url.endsWith('/_app/version.json')) {
			if (version instanceof Error) throw version;
			return Response.json({ version });
		}
		if (url.endsWith('/_app/shell.json'))
			return Response.json({ version: String(version), entry: `start-${version}.js`, files });
		if (new URL(url).pathname === '/') return new Response(`page with start-${version}.js`);
		if (url.includes('/missing')) return new Response('', { status: 404 });
		if (url.includes('/unreachable')) throw new TypeError('Failed to fetch');
		if (url.includes('/gateway-503')) return new Response('no available server', { status: 503 });
		return new Response(`body of ${url}`);
	});
	const self = {
		location: { origin: ORIGIN },
		navigator: { userAgent: 'Chrome/140' },
		clients: {
			claim: async () => {},
			matchAll: async () =>
				Array.from({ length: windows }, () => ({ postMessage: (m: (typeof posted)[number]) => posted.push(m) }))
		},
		skipWaiting: () => {},
		addEventListener: (type: string, handler: Handler) => {
			handlers[type] = handler;
		}
	};
	new Function('self', 'caches', 'fetch', SOURCE)(self, caches, fetch);

	const dispatch = (type: string, request?: FakeRequest, data?: unknown) => {
		const waits: Promise<unknown>[] = [];
		let response: Promise<Response> | undefined;
		handlers[type]({
			request,
			data,
			waitUntil: (p: Promise<unknown>) => waits.push(p),
			respondWith: (p: Promise<Response>) => {
				response = p;
			}
		});
		return { settled: Promise.all(waits), response };
	};
	const get = (url: string, init: Partial<FakeRequest> = {}) =>
		dispatch('fetch', { url: new URL(url, ORIGIN).href, method: 'GET', mode: 'cors', ...init });
	const assetFetches = () => fetch.mock.calls.filter(([i]) => urlOf(i) === ASSET).length;

	return {
		store,
		get,
		assetFetches,
		activate: () => dispatch('activate').settled,
		navigate: async () => {
			const { response, settled } = get('/sessions', { mode: 'navigate' });
			await settled;
			return (await response)?.text();
		},
		open: (url: string) => get(url, { mode: 'navigate' }).response,
		tell: (data: unknown) => dispatch('message', undefined, data).settled,
		stall: (...paths: string[]) => paths.forEach((p) => void stalled.add(p)),
		windows: (n: number) => {
			windows = n;
		},
		build: (...urls: string[]) => {
			files = urls;
		},
		posted,
		release: (next: string | Error) => {
			version = next;
		}
	};
}

describe('service worker app-shell cache', () => {
	it('has every file of the version on the device before a page asks', async () => {
		const sw = boot();
		await sw.activate();
		expect([...(sw.store.get('cctui-shell-v1')?.keys() ?? [])]).toEqual([ASSET, PAGE]);
		expect(sw.posted).toEqual([{ type: 'shell-ready', version: 'v1' }]);

		sw.stall('/_app/immutable/chunks/app.js', '/_app/version.json');
		const res = await sw.get(ASSET).response;
		expect(await res?.text()).toBe(`body of ${ASSET}`);
		expect(sw.assetFetches()).toBe(1);
	});

	it('does not wait for a version check that hangs', async () => {
		const sw = boot();
		await sw.activate();
		sw.stall('/_app/version.json');
		void sw.get('/sessions', { mode: 'navigate' });
		expect(await (await sw.get(ASSET).response)?.text()).toBe(`body of ${ASSET}`);
	});

	it('answers a page load from the kept copy once the network takes too long, or fails', async () => {
		vi.useFakeTimers();
		try {
			const sw = boot();
			await sw.activate();
			expect(await (await sw.open('/sessions'))?.text(), 'the network, in time').toBe(`body of ${ORIGIN}/sessions`);
			sw.stall('/sessions');
			const page = sw.open('/sessions');
			await vi.advanceTimersByTimeAsync(3000);
			expect(await (await page)?.text()).toBe('page with start-v1.js');
			sw.stall('/config.js');
			let config = 'still waiting';
			void sw.get('/config.js').response?.then(async (r) => {
				config = await r.text();
			});
			await vi.advanceTimersByTimeAsync(50);
			expect(config, 'one wait for page and config').toBe(`body of ${ORIGIN}/config.js`);
			expect(await (await sw.open('/gateway-503'))?.text()).toBe('page with start-v1.js');
		} finally {
			vi.useRealTimers();
		}
	});

	it('shows a page of its own when a load fails and there is no copy yet', async () => {
		const sw = boot();
		sw.stall('/_app/version.json');
		const res = await sw.open('/unreachable');
		expect(res?.status).toBe(503);
		expect(await res?.text()).toContain('Try again');
	});

	it('shows that page instead of the words of a gateway, too', async () => {
		const sw = boot();
		sw.stall('/_app/version.json');
		expect(await (await sw.open('/gateway-503'))?.text()).toContain('Try again');
	});

	it('never answers API calls, unhashed files, other origins, writes or pages that are not its own', async () => {
		const sw = boot();
		await sw.activate();
		for (const url of [
			'/api/v1/sessions',
			'/api/v1/_app/immutable/x.js',
			'/_app/version.json',
			'/_app/shell.json',
			'/sw.js',
			'/manifest.webmanifest',
			'https://elsewhere.test/_app/immutable/x.js'
		]) {
			expect(sw.get(url).response, url).toBeUndefined();
		}
		expect(sw.get(ASSET, { method: 'POST' }).response).toBeUndefined();
		for (const url of ['/api/v1/files/1', '/plugins/x/', '/android/', 'https://elsewhere.test/']) {
			expect(sw.open(url), url).toBeUndefined();
		}
	});

	it('keeps an old version while a second window may run it, and clears it with the last one', async () => {
		const sw = boot();
		await sw.activate();
		const next = `${ORIGIN}/_app/immutable/chunks/next.js`;
		sw.release('v2');
		sw.build(ASSET, next);
		await sw.tell({ type: 'shell-sync' });
		expect(versions(sw)).toEqual(['cctui-shell-v1', 'cctui-shell-v2']);
		expect(sw.assetFetches(), 'an unchanged file is copied').toBe(1);
		expect(sw.posted.at(-1)).toEqual({ type: 'shell-ready', version: 'v2' });

		sw.windows(2);
		await sw.tell({ type: 'shell-hello', version: 'v2' });
		expect(versions(sw)).toHaveLength(2);
		sw.windows(1);
		await sw.tell({ type: 'shell-hello', version: 'v2' });
		expect(versions(sw)).toEqual(['cctui-shell-v2']);
	});

	it('takes a version only whole: a missing file leaves the last whole one in charge', async () => {
		const sw = boot();
		await sw.activate();
		sw.release('v2');
		sw.build(ASSET, `${ORIGIN}/_app/immutable/missing.js`);
		await sw.tell({ type: 'shell-sync' });
		expect(sw.store.get('cctui-shell-v2')?.has(PAGE)).toBe(false);
		expect(sw.posted.map((p) => p.version)).toEqual(['v1']);
		expect(await (await sw.open('/gateway-503'))?.text()).toBe('page with start-v1.js');
	});

	it('keeps the cache it has when the version check fails', async () => {
		const sw = boot();
		await sw.activate();
		sw.release(new Error('offline'));
		await sw.navigate();
		await sw.get(ASSET).response;
		expect(sw.assetFetches()).toBe(1);
		expect(versions(sw)).toEqual(['cctui-shell-v1']);
	});

	it('does not cache a failed asset response', async () => {
		const sw = boot();
		await sw.activate();
		const res = await sw.get('/_app/immutable/missing.js').response;
		expect(res?.status).toBe(404);
		expect(sw.store.get('cctui-shell-v1')?.has(`${ORIGIN}/_app/immutable/missing.js`)).toBe(false);
	});

	it('passes assets through until a version is known', async () => {
		const sw = boot();
		sw.release(new Error('offline'));
		await sw.activate();
		await sw.get(ASSET).response;
		expect(sw.store.size).toBe(0);
	});
});
