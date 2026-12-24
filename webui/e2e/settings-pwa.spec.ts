import { expect, test } from '@playwright/test';
import { stubDrawer } from './drawer.fixture';

type Icon = { src: string; sizes: string; type: string; purpose?: string };

test.beforeEach(({ page }) => stubDrawer(page));

test('the web manifest is linked, served as a manifest and installable', async ({ page, request }) => {
	await page.goto('/settings/notifications');
	const href = await page.locator('link[rel="manifest"]').getAttribute('href');
	expect(href).toMatch(/manifest\.webmanifest$/);

	const res = await request.get('/manifest.webmanifest');
	expect(res.status()).toBe(200);
	expect(res.headers()['content-type']).toContain('application/manifest+json');
	const manifest = (await res.json()) as {
		name: string;
		start_url: string;
		display: string;
		theme_color: string;
		background_color: string;
		icons: Icon[];
	};
	expect(manifest.name).toBe('cctui');
	expect(manifest.start_url).toBe('/');
	expect(manifest.display).toBe('standalone');
	expect(manifest.theme_color).toMatch(/^#[0-9a-f]{6}$/i);
	expect(manifest.background_color).toMatch(/^#[0-9a-f]{6}$/i);

	const sizes = manifest.icons.filter((i) => (i.purpose ?? 'any').includes('any')).map((i) => i.sizes);
	expect(sizes).toEqual(expect.arrayContaining(['192x192', '512x512']));
	expect(manifest.icons.some((i) => i.purpose?.includes('maskable'))).toBe(true);
	for (const icon of manifest.icons) {
		const img = await request.get(icon.src);
		expect(img.status(), icon.src).toBe(200);
		expect(img.headers()['content-type'], icon.src).toBe('image/png');
	}
});

test.describe('service worker', () => {
	test.use({ serviceWorkers: 'allow' });

	test('the service worker registers and caches build files, the empty page and its config only', async ({ page }) => {
		await page.goto('/settings/notifications');
		const script = await page.evaluate(async () => {
			const reg = await navigator.serviceWorker.ready;
			return reg.active?.scriptURL ?? '';
		});
		expect(new URL(script).pathname).toBe('/sw.js');

		await page.reload();
		await expect.poll(() => page.evaluate(() => navigator.serviceWorker.controller !== null)).toBe(true);
		await page.reload();

		const cached = async () =>
			page.evaluate(async () => {
				const urls: string[] = [];
				for (const name of await caches.keys()) {
					const cache = await caches.open(name);
					for (const req of await cache.keys()) urls.push(`${name} ${new URL(req.url).pathname}`);
				}
				return urls;
			});
		await expect.poll(async () => (await cached()).length).toBeGreaterThan(0);
		const entries = await cached();
		const shells = new Set<string>();
		for (const entry of entries) {
			if (entry === 'cctui-config /config.js') continue;
			const [name, path] = entry.split(' ');
			expect(name).toMatch(/^cctui-shell-/);
			expect(path).toMatch(/^\/(_app\/immutable\/|__shell\/page$)/);
			shells.add(name);
		}
		expect(shells.size).toBe(1);
	});
});

test('notifications settings explain the iOS home-screen install', async ({ page }) => {
	await page.goto('/settings/notifications');
	await expect(page.getByText('Add to Home Screen').filter({ visible: true })).toHaveCount(1);
});
