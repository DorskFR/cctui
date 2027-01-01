const FALLBACK_TITLE = 'cctui';
const RESOLVED_TITLE = 'Resolved';
const SHELL_PREFIX = 'cctui-shell-';
const SHELL_PATH = '/_app/immutable/';
const VERSION_URL = '/_app/version.json';
/** Every script and style of a build, written by scripts/shell-files.mjs. */
const FILES_URL = '/_app/shell.json';
/** Where a shell keeps its page. Written last: a shell that has it is complete. */
const PAGE_KEY = '/__shell/page';
const CONFIG_PATH = '/config.js';
const CONFIG_CACHE = 'cctui-config';
/** How long a page or a check may wait for the network. */
const PATIENCE_MS = 3000;
const FILE_MS = 60000;
const SILENCE_MS = 10000;
const PARALLEL = 4;
const KEEP_SHELLS = 4;
/** Navigations that are not the app's own pages. */
const NOT_PAGES = ['/api/', '/plugins/', '/android', '/_app/'];
const SHARE_PATH = '/share';
const SHARE_CACHE = 'cctui-share';
const SHARE_STASH = '/__share/';
const SHARE_FIELDS = ['title', 'text', 'url'];
/** The session to share to, by id. Only our own page may name one, on behalf of a native shell: a form of another
 *  site arrives as a navigation, and a link never gets here. */
const SHARE_TARGET = 'target';
/** Longer text waits with the files: servers refuse long addresses. */
const SHARE_TEXT_MAX = 1500;
const SHARES_KEPT = 3;
const API = '/api/v1';
const LOOKUP_MS = 4000;

let shellName = null;
let syncing = null;
let silentUntil = 0;

// WebKit revokes a subscription whose pushes show nothing, so a retract there
// leaves a quiet "resolved" line in place of the closed notice.
function mustShowEveryPush() {
	const ua = self.navigator.userAgent;
	return /AppleWebKit/.test(ua) && !/Chrome\/|Chromium\//.test(ua);
}

function safeUrl(raw) {
	try {
		const url = new URL(raw || '/', self.location.origin);
		return url.protocol === 'https:' || url.protocol === 'http:' ? url.href : null;
	} catch {
		return null;
	}
}

function parse(event) {
	try {
		return event.data ? event.data.json() : null;
	} catch {
		return null;
	}
}

/** The prompt in full, read with the sign-in this browser has. Null when it is
 *  signed out or offline, or when the whole command cannot be shown: nothing is
 *  approved unread. */
async function readPrompt(prompt) {
	const abort = new AbortController();
	const timer = setTimeout(() => abort.abort(), LOOKUP_MS);
	try {
		const res = await fetch(`${API}/waiting`, {
			credentials: 'include',
			cache: 'no-store',
			signal: abort.signal
		});
		if (!res.ok) return null;
		const { items } = await res.json();
		const item = items.find(
			(i) =>
				i.kind === 'permission' && i.session_id === prompt.session && i.ref_id === prompt.request
		);
		return item && item.detail && !item.cut ? item : null;
	} catch {
		return null;
	} finally {
		clearTimeout(timer);
	}
}

const ANSWERS = { allow: 'Allow', deny: 'Deny' };

async function showPrompt(msg) {
	const item = await readPrompt(msg.prompt);
	if (!item) return show(msg);
	return self.registration.showNotification(msg.title || FALLBACK_TITLE, {
		body: [item.session_label, `${item.title}: ${item.detail}`].filter(Boolean).join('\n'),
		tag: msg.tag || undefined,
		renotify: Boolean(msg.renotify && msg.tag),
		data: { url: msg.data && msg.data.url, actions: {}, notice: msg.prompt.notification },
		actions: [
			{ action: 'allow', title: ANSWERS.allow },
			{ action: 'deny', title: ANSWERS.deny }
		]
	});
}

/** What came of the answer: `taken`, `late` or `lost`. */
async function answerPrompt(notice, action) {
	try {
		const res = await fetch(`${API}/notifications/${encodeURIComponent(notice)}/act`, {
			method: 'POST',
			credentials: 'include',
			headers: { 'content-type': 'application/json' },
			body: JSON.stringify({ action, note: null, channel: 'web' })
		});
		if (res.ok) return 'taken';
		return res.status === 409 ? 'late' : 'lost';
	} catch {
		return 'lost';
	}
}

async function onAnswer(data, action) {
	const outcome = await answerPrompt(data.notice, action);
	if (outcome === 'lost') await focusOrOpen(data.url);
	if (outcome === 'late') {
		await self.registration.showNotification(`"${ANSWERS[action]}" did not count`, {
			body: 'This question was already answered or closed.',
			tag: `late-${data.notice}`,
			silent: true,
			data: { url: data.url, actions: {} }
		});
	}
}

function show(msg) {
	const actions = Array.isArray(msg.actions) ? msg.actions : [];
	const links = {};
	for (const a of actions) links[a.action] = a.url;
	return self.registration.showNotification(msg.title || FALLBACK_TITLE, {
		body: msg.session || undefined,
		tag: msg.tag || undefined,
		renotify: Boolean(msg.renotify && msg.tag),
		data: { url: msg.data && msg.data.url, actions: links },
		actions: actions.map((a) => ({ action: a.action, title: a.title }))
	});
}

async function close(msg) {
	const shown = await self.registration.getNotifications({ tag: msg.tag });
	for (const n of shown) n.close();
	if (mustShowEveryPush()) {
		await self.registration.showNotification(msg.title || RESOLVED_TITLE, {
			tag: msg.tag,
			silent: true
		});
	}
}

async function focusOrOpen(raw) {
	const url = safeUrl(raw) || safeUrl('/');
	const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
	const open = windows.find((c) => c.url === url);
	if (open) return open.focus();
	return self.clients.openWindow(url);
}

function isShellAsset(request) {
	if (request.method !== 'GET') return false;
	const url = new URL(request.url);
	return url.origin === self.location.origin && url.pathname.startsWith(SHELL_PATH);
}

const after = (ms) => new Promise((done) => setTimeout(done, ms));

function limited(input, ms, init = {}) {
	const abort = new AbortController();
	const timer = setTimeout(() => abort.abort(), ms);
	return fetch(input, { ...init, signal: abort.signal }).finally(() => clearTimeout(timer));
}

/** Newest first; the running version before all others. */
async function shells() {
	const names = (await caches.keys()).filter((n) => n.startsWith(SHELL_PREFIX)).reverse();
	return names.sort((a, b) => Number(b === shellName) - Number(a === shellName));
}

/** File names carry their content's hash, so a copy from any version is right. */
async function kept(key) {
	for (const name of await shells()) {
		const hit = await (await caches.open(name)).match(key, { ignoreVary: true });
		if (hit) return hit;
	}
	return null;
}

async function announce(version) {
	const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
	for (const client of windows) client.postMessage({ type: 'shell-ready', version });
}

async function fetchInto(cache, url) {
	if (await cache.match(url)) return;
	const res = (await kept(url)) || (await limited(url, FILE_MS, { priority: 'low' }));
	if (res.status !== 200) throw new Error(`${url}: ${res.status}`);
	await cache.put(url, res.clone());
}

/** Bring all files of `version` onto the device, its page last. */
async function complete(version) {
	const cache = await caches.open(SHELL_PREFIX + version);
	if (await cache.match(PAGE_KEY)) return announce(version);
	const connection = self.navigator.connection;
	if (connection && connection.saveData) return;
	const list = await (await limited(FILES_URL, FILE_MS, { cache: 'no-store' })).json();
	if (list.version !== version) return;
	const queue = [...list.files];
	const worker = async () => {
		for (let url = queue.shift(); url; url = queue.shift()) await fetchInto(cache, url);
	};
	await Promise.all(Array.from({ length: PARALLEL }, worker));
	const page = await limited('/', FILE_MS, { cache: 'no-store' });
	const settings = await caches.open(CONFIG_CACHE);
	if (!(await settings.match(CONFIG_PATH))) {
		const res = await limited(CONFIG_PATH, FILE_MS, { cache: 'no-store' });
		if (res.status !== 200) throw new Error(`${CONFIG_PATH}: ${res.status}`);
		await settings.put(CONFIG_PATH, res);
	}
	// A release in between answers with the next version's page.
	if (page.status !== 200 || !(await page.clone().text()).includes(list.entry)) return;
	await cache.put(PAGE_KEY, page);
	return announce(version);
}

/** A page of an older version may still be open and need its files: only the
 *  last window left clears them away. */
async function dropOldShells(version) {
	const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
	const keep = SHELL_PREFIX + version;
	const others = (await shells()).filter((n) => n !== keep && n !== shellName);
	const stale = windows.length <= 1 ? others : others.slice(KEEP_SHELLS);
	await Promise.all(stale.map((n) => caches.delete(n)));
}

async function syncVersion() {
	try {
		const res = await limited(VERSION_URL, PATIENCE_MS, { cache: 'no-store' });
		const body = res.ok ? await res.json() : null;
		if (!body || typeof body.version !== 'string') return;
		shellName = SHELL_PREFIX + body.version;
		await complete(body.version);
	} catch {
		/* offline or full: keep serving what is there, the next check goes on */
	}
}

function startSync() {
	syncing ??= syncVersion().finally(() => {
		syncing = null;
	});
	return syncing;
}

async function fromShell(request) {
	const hit = await kept(request);
	if (hit) return hit;
	const res = await fetch(request);
	const name = shellName || (await shells())[0];
	if (name && res.status === 200) {
		const cache = await caches.open(name);
		await cache.put(request, res.clone()).catch(() => {});
	}
	return res;
}

/** What the network says within its time, else the copy. Without a copy the
 *  network is waited for, whatever it takes. One wait is enough for a page and
 *  its config: a network found silent is not waited for again right away. */
async function networkOr(network, copy) {
	if (!copy) return network;
	const wait = Date.now() < silentUntil ? 0 : PATIENCE_MS;
	const answer = network.then(
		(res) => {
			silentUntil = 0;
			return res;
		},
		() => null
	);
	const res = await Promise.race([answer, after(wait)]);
	if (wait && res === undefined) silentUntil = Date.now() + SILENCE_MS;
	return res && res.status < 500 ? res : copy;
}

/** For a device that has no copy yet: an error of the browser's own cannot be
 *  left in an app. */
const NO_PAGE = `<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><title>cctui</title>
<body style="margin:0;min-height:100vh;display:grid;place-content:center;gap:16px;text-align:center;font:16px system-ui;background:#0f1115;color:#e6e8ee">
<p>cctui does not answer.<br>This page tries again by itself.</p>
<p><a href="" style="color:#4fc3f7">Try again</a></p>
<meta http-equiv="refresh" content="5">`;

/** The page holds no data of anybody; it is the same for every address. */
async function openPage(request) {
	const res = await networkOr(fetch(request), await kept(PAGE_KEY)).catch(() => null);
	if (res && !(res.status >= 500 && !(res.headers.get('content-type') ?? '').includes('html'))) return res;
	return new Response(NO_PAGE, {
		status: 503,
		headers: { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' }
	});
}

async function config(request) {
	const cache = await caches.open(CONFIG_CACHE);
	const network = fetch(request).then(async (res) => {
		if (res.status === 200) await cache.put(CONFIG_PATH, res.clone()).catch(() => {});
		return res;
	});
	return networkOr(network, await cache.match(CONFIG_PATH));
}

function isPage(request) {
	if (request.mode !== 'navigate' || request.method !== 'GET') return false;
	const { origin, pathname } = new URL(request.url);
	return origin === self.location.origin && !NOT_PAGES.some((p) => pathname.startsWith(p));
}

function isConfig(request) {
	const { origin, pathname } = new URL(request.url);
	return request.method === 'GET' && origin === self.location.origin && pathname === CONFIG_PATH;
}

function isShare(request) {
	if (request.method !== 'POST') return false;
	const url = new URL(request.url);
	return url.origin === self.location.origin && url.pathname === SHARE_PATH;
}

/** Shares nobody took. An id starts with its time, so the names sort by age. */
async function dropOldShares(cache) {
	const idOf = (req) => new URL(req.url).pathname.slice(SHARE_STASH.length).split('/')[0];
	const all = await cache.keys();
	const keep = new Set([...new Set(all.map(idOf))].sort().slice(1 - SHARES_KEPT));
	await Promise.all(all.filter((req) => !keep.has(idOf(req))).map((req) => cache.delete(req)));
}

async function receiveShare(request) {
	const page = new URL(SHARE_PATH, self.location.origin);
	const lost = () => {
		const url = new URL(page);
		url.searchParams.set('lost', '1');
		return Response.redirect(url.href, 303);
	};
	let form = null;
	try {
		form = await request.formData();
	} catch {
		return lost();
	}
	/** What waits in the cache, by its last path part. */
	const stash = new Map();
	form.getAll('files')
		.filter((f) => typeof f !== 'string' && f.size > 0)
		.forEach((f, i) => {
			const headers = {
				'content-type': f.type || 'application/octet-stream',
				'x-share-name': encodeURIComponent(f.name || `shared-${i + 1}`)
			};
			stash.set(String(i), new Response(f, { headers }));
		});
	for (const key of SHARE_FIELDS) {
		const v = form.get(key);
		if (typeof v !== 'string' || !v.trim()) continue;
		if (encodeURIComponent(v).length <= SHARE_TEXT_MAX) page.searchParams.set(key, v);
		else stash.set(key, new Response(v));
	}
	const target = form.get(SHARE_TARGET);
	if (typeof target === 'string' && target && request.mode !== 'navigate') stash.set(SHARE_TARGET, new Response(target));
	if (stash.size) {
		const id = Date.now().toString(36) + Math.random().toString(36).slice(2, 8);
		try {
			const cache = await caches.open(SHARE_CACHE);
			await dropOldShares(cache);
			await Promise.all(
				[...stash].map(([part, res]) =>
					cache.put(new URL(`${SHARE_STASH}${id}/${part}`, self.location.origin).href, res)
				)
			);
		} catch {
			return lost();
		}
		page.searchParams.set('files', id);
	}
	return Response.redirect(page.href, 303);
}

self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (event) =>
	event.waitUntil(Promise.all([self.clients.claim(), startSync()]))
);

self.addEventListener('fetch', (event) => {
	const { request } = event;
	if (isShare(request)) event.respondWith(receiveShare(request));
	else if (isPage(request)) {
		event.respondWith(openPage(request));
		event.waitUntil(startSync());
	} else if (isShellAsset(request)) event.respondWith(fromShell(request));
	else if (isConfig(request)) event.respondWith(config(request));
});

self.addEventListener('message', (event) => {
	const msg = event.data || {};
	if (msg.type === 'shell-hello') event.waitUntil(dropOldShells(msg.version));
	else if (msg.type === 'shell-sync') event.waitUntil(startSync());
});

self.addEventListener('push', (event) => {
	const msg = parse(event);
	if (!msg) return;
	event.waitUntil(msg.type === 'close' ? close(msg) : msg.prompt ? showPrompt(msg) : show(msg));
});

self.addEventListener('notificationclick', (event) => {
	event.notification.close();
	const data = event.notification.data || {};
	if (data.notice && (event.action === 'allow' || event.action === 'deny')) {
		event.waitUntil(onAnswer(data, event.action));
		return;
	}
	const link = event.action && data.actions ? data.actions[event.action] : null;
	event.waitUntil(focusOrOpen(link || data.url));
});
