const FALLBACK_TITLE = 'cctui';
const RESOLVED_TITLE = 'Resolved';
const SHELL_PREFIX = 'cctui-shell-';
const SHELL_PATH = '/_app/immutable/';
const VERSION_URL = '/_app/version.json';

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

self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (event) =>
	event.waitUntil(Promise.all([self.clients.claim(), startSync()]))
);

self.addEventListener('fetch', (event) => {
	const { request } = event;
	if (request.mode === 'navigate') event.waitUntil(startSync());
	else if (isShellAsset(request)) event.respondWith(fromShell(request));
});

self.addEventListener('push', (event) => {
	const msg = parse(event);
	if (!msg) return;
	event.waitUntil(msg.type === 'close' ? close(msg) : show(msg));
});

self.addEventListener('notificationclick', (event) => {
	event.notification.close();
	const data = event.notification.data || {};
	const link = event.action && data.actions ? data.actions[event.action] : null;
	event.waitUntil(focusOrOpen(link || data.url));
});
