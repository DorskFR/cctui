const FALLBACK_TITLE = 'cctui';
const RESOLVED_TITLE = 'Resolved';
const SHELL_PREFIX = 'cctui-shell-';
const SHELL_PATH = '/_app/immutable/';
const VERSION_URL = '/_app/version.json';
const SHARE_PATH = '/share';
const SHARE_CACHE = 'cctui-share';
const SHARE_STASH = '/__share/';
const SHARE_FIELDS = ['title', 'text', 'url'];
const API = '/api/v1';
const LOOKUP_MS = 4000;

let shellName = null;
let syncing = null;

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

async function showPrompt(msg) {
	const item = await readPrompt(msg.prompt);
	if (!item) return show(msg);
	return self.registration.showNotification(msg.title || FALLBACK_TITLE, {
		body: [item.session_label, `${item.title}: ${item.detail}`].filter(Boolean).join('\n'),
		tag: msg.tag || undefined,
		renotify: Boolean(msg.renotify && msg.tag),
		data: { url: msg.data && msg.data.url, actions: {}, notice: msg.prompt.notification },
		actions: [
			{ action: 'allow', title: 'Allow' },
			{ action: 'deny', title: 'Deny' }
		]
	});
}

/** False when the answer was not taken; the session then has to be opened. */
async function answerPrompt(notice, action) {
	try {
		const res = await fetch(`${API}/notifications/${encodeURIComponent(notice)}/act`, {
			method: 'POST',
			credentials: 'include',
			headers: { 'content-type': 'application/json' },
			body: JSON.stringify({ action, note: null, channel: 'web' })
		});
		// 409: answered somewhere else in the meantime.
		return res.ok || res.status === 409;
	} catch {
		return false;
	}
}

async function onAnswer(data, action) {
	if (!(await answerPrompt(data.notice, action))) await focusOrOpen(data.url);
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

async function adoptVersion(version) {
	shellName = SHELL_PREFIX + version;
	const names = await caches.keys();
	const stale = names.filter((n) => n.startsWith(SHELL_PREFIX) && n !== shellName);
	await Promise.all(stale.map((n) => caches.delete(n)));
}

async function syncVersion() {
	try {
		const res = await fetch(VERSION_URL, { cache: 'no-store' });
		const body = res.ok ? await res.json() : null;
		if (body && typeof body.version === 'string') await adoptVersion(body.version);
	} catch {
		/* offline: keep serving the cache we have */
	}
}

function startSync() {
	syncing = syncVersion().finally(() => {
		syncing = null;
	});
	return syncing;
}

async function currentShell() {
	if (syncing) await syncing;
	if (shellName) return shellName;
	const names = (await caches.keys()).filter((n) => n.startsWith(SHELL_PREFIX));
	return names.length === 1 ? names[0] : null;
}

async function fromShell(request) {
	const name = await currentShell();
	if (!name) return fetch(request);
	const cache = await caches.open(name);
	const hit = await cache.match(request);
	if (hit) return hit;
	const res = await fetch(request);
	if (res.status === 200) await cache.put(request, res.clone()).catch(() => {});
	return res;
}

function isShare(request) {
	if (request.method !== 'POST') return false;
	const url = new URL(request.url);
	return url.origin === self.location.origin && url.pathname === SHARE_PATH;
}

async function receiveShare(request) {
	const target = new URL(SHARE_PATH, self.location.origin);
	let form = null;
	try {
		form = await request.formData();
	} catch {
		return Response.redirect(target.href, 303);
	}
	for (const key of SHARE_FIELDS) {
		const v = form.get(key);
		if (typeof v === 'string' && v.trim()) target.searchParams.set(key, v);
	}
	const files = form.getAll('files').filter((f) => typeof f !== 'string' && f.size > 0);
	if (files.length) {
		const id = Date.now().toString(36) + Math.random().toString(36).slice(2, 8);
		await caches.delete(SHARE_CACHE);
		const cache = await caches.open(SHARE_CACHE);
		await Promise.all(
			files.map((f, i) =>
				cache.put(
					new URL(`${SHARE_STASH}${id}/${i}`, self.location.origin).href,
					new Response(f, {
						headers: {
							'content-type': f.type || 'application/octet-stream',
							'x-share-name': encodeURIComponent(f.name || `shared-${i + 1}`)
						}
					})
				)
			)
		);
		target.searchParams.set('files', id);
	}
	return Response.redirect(target.href, 303);
}

self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (event) =>
	event.waitUntil(Promise.all([self.clients.claim(), startSync()]))
);

self.addEventListener('fetch', (event) => {
	const { request } = event;
	if (isShare(request)) event.respondWith(receiveShare(request));
	else if (request.mode === 'navigate') event.waitUntil(startSync());
	else if (isShellAsset(request)) event.respondWith(fromShell(request));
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
