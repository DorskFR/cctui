import { expect, test, type Page } from '@playwright/test';
import { ALL_FEATURES } from '../src/lib/features.fixture';
import { resize, stubApi, watch } from './tiles.fixture';

const SHOTS = process.env.PAGE_HEADER_SHOTS;
const langfuse = { available: false, host: null, public_host: null, project_id: null };

const PAGES = ['/', '/bookmarks', '/accounts', '/schedules', '/webhooks', '/activity'];

async function stub(page: Page) {
	await stubApi(page, []);
	await page.route('**/api/v1/capabilities', (route) =>
		route.fulfill({
			json: {
				langfuse,
				distribution: 'full',
				workspace: true,
				experimental: false,
				features: ALL_FEATURES,
				switchable: ALL_FEATURES
			}
		})
	);
	await page.route(/\/api\/v1\/activity(\?|$)/, (route) => route.fulfill({ json: { items: [], next: null } }));
}

async function measure(page: Page) {
	return page.locator('[data-pagehead]').evaluateAll((heads) =>
		heads.map((head) => {
			const box = head.getBoundingClientRect();
			const next = head.nextElementSibling?.getBoundingClientRect() ?? null;
			const h1 = head.querySelector('h1')!;
			return {
				top: Math.round(h1.getBoundingClientRect().top),
				fontSize: getComputedStyle(h1).fontSize,
				gap: next ? Math.round(next.top - box.bottom) : null,
				height: Math.round(box.height)
			};
		})
	);
}

type Head = Awaited<ReturnType<typeof measure>>[number];

test('every top-level page opens on one header, at 390px and 1280px', async ({ page }) => {
	test.setTimeout(60_000);
	const errors = watch(page);
	await stub(page);
	const seen: Record<number, Record<string, Head>> = { 390: {}, 1280: {} };
	for (const path of PAGES) {
		await page.setViewportSize({ width: 390, height: 900 });
		await page.goto(path, { waitUntil: 'domcontentloaded' });
		const head = page.locator('main [data-pagehead]');
		for (const width of [390, 1280]) {
			await resize(page, { width, height: 900 });
			await expect(head, path).toHaveCount(1, { timeout: 30_000 });
			await expect(head.locator('h1'), path).toBeVisible();
			const [m] = await measure(page);
			seen[width][path] = m;
			if (SHOTS) {
				const name = path === '/' ? 'usage' : path.slice(1);
				await page.screenshot({
					path: `${SHOTS}/head-${name}-${width}.png`,
					clip: { x: 0, y: 0, width, height: 200 }
				});
			}
		}
		if (path === '/accounts')
			await test.step('/accounts is its own page, not the Settings section', async () => {
				await expect(page.getByRole('heading', { level: 1, name: 'Accounts' })).toBeVisible({ timeout: 30_000 });
				await expect(page.getByRole('button', { name: 'New account' })).toBeVisible();
				await expect(page.getByRole('button', { name: 'Add pool' })).toBeVisible();
				await expect(page).toHaveURL(/\/accounts$/);
				await expect(page.locator('#provider-accounts')).toHaveCount(0);
				await expect(page.getByRole('heading', { name: 'Provider accounts' })).toHaveCount(0);
			});
	}
	for (const [width, heads] of Object.entries(seen)) {
		console.log(`page-heads-${width}`, JSON.stringify(heads));
		const tops = new Set(PAGES.map((p) => heads[p].top));
		expect([...tops], `same top offset on every page at ${width}px`).toHaveLength(1);
		const sizes = new Set(PAGES.map((p) => heads[p].fontSize));
		expect([...sizes], `same title size on every page at ${width}px`).toHaveLength(1);
		const gaps = new Set(PAGES.map((p) => heads[p].gap));
		expect([...gaps], `same header-to-content gap at ${width}px`).toHaveLength(1);
	}
	expect(errors).toEqual([]);
});
