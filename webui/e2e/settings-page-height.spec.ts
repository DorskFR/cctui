import { expect, test, type Page } from '@playwright/test';
import { join } from 'node:path';
import { stubDrawer } from './drawer.fixture';

const PHONE = { width: 390, height: 844 };
const MAX_SCREENS = 3;
const SHOTS = process.env.SETTINGS_SHOTS_DIR;

/** Only `/me` is typed: every other admin read gets the generic `[]`, which each
 *  Instance panel must turn into an empty state rather than a crash. */
const ADMIN: Record<string, unknown> = {
	'/me': { id: 'u1', user_id: 'u1', name: 'dorsk', user_name: 'dorsk', role: 'admin', scopes: ['read', 'enroll'] }
};

const PAGES = ['appearance', 'layout', 'accounts', 'sessions', 'privacy', 'notifications', 'plugins', 'about'];

async function open(page: Page, slug: string) {
	await page.setViewportSize(PHONE);
	await page.goto(`/settings/${slug}`);
}

/** A navigation inside the app, as a link does it: no page load. */
const visit = (page: Page, slug: string) =>
	page.evaluate((to) => {
		const a = document.createElement('a');
		a.href = to;
		document.body.append(a);
		a.click();
		a.remove();
	}, `/settings/${slug}`);

async function measure(page: Page, slug: string) {
	const body = page.locator(`[data-settings-page="${slug}"]`);
	await expect(body).toBeVisible();
	await expect(body.locator('[data-setting-section]').first()).toBeVisible();
	await page.evaluate(() => document.fonts.ready);

	const bottom = await body.evaluate((el) => {
		let y = el.getBoundingClientRect().bottom;
		for (let p = el.parentElement; p; p = p.parentElement) y += p.scrollTop;
		return y + window.scrollY;
	});
	if (SHOTS) await page.screenshot({ path: join(SHOTS, `${slug}-390.png`), fullPage: true });
	expect(bottom / PHONE.height, `${slug} is ${Math.round(bottom)}px tall`).toBeLessThanOrEqual(MAX_SCREENS);
}

test.describe('phone: every settings page fits in three screens', () => {
	test.beforeEach(({ page }) => stubDrawer(page));

	test('every page', async ({ page }) => {
		await open(page, PAGES[0]);
		for (const slug of PAGES)
			await test.step(`Settings › ${slug}`, async () => {
				await visit(page, slug);
				await measure(page, slug);
			});
	});

	test('every page only an admin has', async ({ page }) => {
		await page.route(
			(url) => url.pathname.replace('/api/v1', '') in ADMIN,
			(route) => route.fulfill({ json: ADMIN[new URL(route.request().url()).pathname.replace('/api/v1', '')] })
		);
		await open(page, 'users');
		for (const slug of ['users', 'dispatchers', 'instance'])
			await test.step(`Settings › ${slug}`, async () => {
				await visit(page, slug);
				await measure(page, slug);
			});
		await expect(page.getByText('No storage figures from the server yet.', { exact: true })).toHaveCount(1);
		await expect(page.getByText('The server sent nothing to show here.', { exact: true })).toHaveCount(4);
	});
});

test('phone: the guides open from Help, not from Settings', async ({ page }) => {
	await stubDrawer(page);
	await page.setViewportSize(PHONE);
	await page.goto('/settings/about');
	await page.locator('[data-journey="open-help"]').click();
	await expect(page).toHaveURL(/\/help$/);
	await expect(page.locator('[data-help-guides]')).toBeVisible();
	if (SHOTS) await page.screenshot({ path: join(SHOTS, 'help-390.png'), fullPage: true });
});
