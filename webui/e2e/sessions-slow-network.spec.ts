import { createServer, request as forward } from 'node:http';
import type { AddressInfo } from 'node:net';
import { expect, test, type Page, type Route } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const SHOTS = process.env.SLOW_SHOTS_DIR;
test.use({ viewport: { width: 390, height: 844 }, serviceWorkers: 'allow' });

const nav = (page: Page, name: string) => page.locator('nav.bar').getByRole('link', { name, exact: true });

/** The answers of `stubApi`, taken out of it to be given by a server. */
async function apiAnswers(sessions: unknown[]) {
	let answer: (route: Route) => Promise<void> = async () => {};
	const taker = {
		route: async (glob: string, handler: typeof answer) => {
			if (glob === '**/api/v1/**') answer = handler;
		}
	};
	await stubApi(taker as unknown as Page, sessions);
	return answer;
}

/** The site behind a network that can stop answering without closing anything.
 *  No `page.route` on such a page: with one active, the page's requests never
 *  reach its service worker. */
async function network(site: string, sessions: unknown[]) {
	let hangs = false;
	const api = await apiAnswers(sessions);
	const server = createServer((req, res) => {
		if (hangs) return;
		const url = new URL(req.url ?? '/', site);
		if (url.pathname.startsWith('/api/v1/')) {
			const fulfill = async ({ json }: { json: unknown }) => {
				res.setHeader('content-type', 'application/json');
				res.end(JSON.stringify(json));
			};
			void api({ request: () => ({ url: () => url.href }), fulfill } as unknown as Route);
			return;
		}
		const up = forward(url, { method: req.method, headers: req.headers }, (answer) => {
			res.writeHead(answer.statusCode ?? 502, answer.headers);
			answer.pipe(res);
		});
		up.on('error', () => res.destroy());
		req.pipe(up);
	});
	server.on('upgrade', (_req, socket) => socket.destroy());
	await new Promise<void>((done) => server.listen(0, '127.0.0.1', done));
	return {
		site: `http://localhost:${(server.address() as AddressInfo).port}`,
		stall: () => {
			hangs = true;
		},
		/** What hung is lost, new requests are answered. */
		resume: () => {
			hangs = false;
			server.closeAllConnections();
		},
		close: () => {
			server.closeAllConnections();
			server.close();
		}
	};
}

/** Polled from here: `waitForFunction` takes the promise of an async check for a yes. */
async function wholeVersionOnDevice(page: Page) {
	const whole = () =>
		page.evaluate(async () => {
			if (!navigator.serviceWorker.controller) return false;
			for (const name of await caches.keys())
				if (name.startsWith('cctui-shell-') && (await (await caches.open(name)).match('/__shell/page'))) return true;
			return false;
		});
	await expect.poll(whole, { timeout: 30_000 }).toBe(true);
}

test('on a network that hangs, every main tab opens from the device and half-written text stays', async ({ page, baseURL }) => {
	test.setTimeout(90_000);
	const net = await network(baseURL!, [session(0)]);
	await page.goto(`${net.site}/sessions`);
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await wholeVersionOnDevice(page);
	const composer = page.locator('[data-journey="composer"] textarea');
	await composer.fill('half a sentence');
	await page.waitForTimeout(400);
	await page.goto(`${net.site}/sessions`);
	await expect(page.locator('[data-journey="session"]').first()).toBeVisible();
	net.stall();

	const took: Record<string, number> = {};
	for (const name of ['Usage', 'Bookmarks', 'Accounts', 'Context', 'Schedules', 'Webhooks', 'Settings', 'Sessions']) {
		if (name === 'Settings') {
			await page.locator('[data-journey="user-menu"]').click();
			const item = page.getByRole('menuitem', { name });
			await expect(item).toBeVisible();
			const from = Date.now();
			await item.click();
			await page.waitForURL((u) => u.pathname.startsWith('/settings'), { timeout: 5000 });
			took[name] = Date.now() - from;
			continue;
		}
		const link = nav(page, name);
		const href = await link.getAttribute('href');
		const from = Date.now();
		await link.click();
		await expect(link).toHaveAttribute('aria-current', 'page');
		await page.waitForURL((u) => u.pathname.startsWith(href!) && (href !== '/' || u.pathname === '/'), { timeout: 5000 });
		took[name] = Date.now() - from;
	}
	expect(Math.max(...Object.values(took)), JSON.stringify(took)).toBeLessThan(1000);

	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await expect(composer).toHaveValue('half a sentence');
	net.close();
});

test('a page load on a network that hangs starts from the kept copy, says so, and goes on by itself', async ({ page, baseURL }) => {
	test.setTimeout(60_000);
	const net = await network(baseURL!, [session(0)]);
	await page.goto(`${net.site}/sessions`);
	await wholeVersionOnDevice(page);
	net.stall();
	await page.reload({ waitUntil: 'domcontentloaded', timeout: 20_000 });
	await expect(page.getByTestId('maintenance-screen')).toBeVisible({ timeout: 6000 });
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/slow-start.png` });
	net.resume();
	await expect(page.locator('[data-journey="session"]').first()).toBeVisible({ timeout: 20_000 });
	net.close();
});

test('a page whose code is slow to come shows a line, and marks the tapped entry at once', async ({ browser }) => {
	const context = await browser.newContext({ viewport: { width: 390, height: 844 }, serviceWorkers: 'block' });
	const page = await context.newPage();
	await stubApi(page, [session(0)]);
	await page.goto('/sessions');
	await expect(page.locator('[data-journey="session"]').first()).toBeVisible();
	let release = () => {};
	const held = new Promise<void>((done) => {
		release = done;
	});
	await page.route('**/_app/immutable/**', async (route) => {
		await held;
		await route.continue();
	});
	await nav(page, 'Schedules').click({ noWaitAfter: true });
	await expect(nav(page, 'Schedules')).toHaveAttribute('aria-current', 'page', { timeout: 250 });
	await expect(page.getByTestId('slow-load')).toBeVisible();
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/slow-line.png` });
	release();
	await page.waitForURL('**/schedules');
	await expect(page.getByTestId('slow-load')).toHaveCount(0);
	await context.close();
});
