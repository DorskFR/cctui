import { createServer, request as forward } from 'node:http';
import type { AddressInfo } from 'node:net';
import { expect, test, type Page } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const SHOTS = process.env.SLOW_SHOTS_DIR;
test.use({ viewport: { width: 390, height: 844 }, serviceWorkers: 'allow' });

const nav = (page: Page, name: string) => page.locator('nav.bar').getByRole('link', { name, exact: true });

/** The site behind a network that can stop answering without closing anything.
 *  Held here and not with a route: a route takes a request before the page's
 *  service worker gets to see it. */
async function network(site: string) {
	let hangs = false;
	const server = createServer((req, res) => {
		if (hangs) return;
		const up = forward(new URL(req.url ?? '/', site), { method: req.method, headers: req.headers }, (answer) => {
			res.writeHead(answer.statusCode ?? 502, answer.headers);
			answer.pipe(res);
		});
		up.on('error', () => res.destroy());
		req.pipe(up);
	});
	await new Promise<void>((done) => server.listen(0, '127.0.0.1', done));
	return {
		site: `http://localhost:${(server.address() as AddressInfo).port}`,
		stall: () => {
			hangs = true;
		},
		close: () => {
			server.closeAllConnections();
			server.close();
		}
	};
}

async function wholeVersionOnDevice(page: Page) {
	await page.waitForFunction(
		async () => {
			for (const name of await caches.keys())
				if (name.startsWith('cctui-shell-') && (await (await caches.open(name)).match('/__shell/page'))) return true;
			return false;
		},
		null,
		{ timeout: 30_000, polling: 200 }
	);
}

test('on a network that hangs, every main tab opens from the device and half-written text stays', async ({ page, baseURL }) => {
	test.setTimeout(90_000);
	const net = await network(baseURL!);
	await stubApi(page, [session(0)]);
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
		const link = nav(page, name);
		const href = await link.getAttribute('href');
		const from = Date.now();
		await link.click();
		await expect(link).toHaveAttribute('aria-current', 'page');
		await page.waitForURL((u) => u.pathname.startsWith(href!) && (href !== '/' || u.pathname === '/'), { timeout: 5000 });
		took[name] = Date.now() - from;
	}
	console.log(JSON.stringify(took));
	expect(Math.max(...Object.values(took)), JSON.stringify(took)).toBeLessThan(1000);

	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await expect(composer).toHaveValue('half a sentence');
	net.close();
});

test('a page load on a network that hangs starts from the kept copy', async ({ page, baseURL }) => {
	test.setTimeout(60_000);
	const net = await network(baseURL!);
	await stubApi(page, [session(0)]);
	await page.goto(`${net.site}/sessions`);
	await wholeVersionOnDevice(page);
	net.stall();
	await page.reload({ waitUntil: 'domcontentloaded', timeout: 20_000 });
	await expect(page.locator('[data-journey="session"]').first()).toBeVisible({ timeout: 10_000 });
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
