import { expect, test } from '@playwright/test';
import { join } from 'node:path';
import { stubDrawer } from './drawer.fixture';

const PHONE = { width: 390, height: 844 };
const MAX_SCREENS = 3;
const SHOTS = process.env.SETTINGS_SHOTS_DIR;

test.beforeEach(({ page }) => stubDrawer(page));

// The guides curriculum still sits under About until it moves to Help, so About
// is measured to the end of its own section.
const PAGES = [
	{ slug: 'appearance', until: '[data-settings-page="appearance"]' },
	{ slug: 'layout', until: '[data-settings-page="layout"]' },
	{ slug: 'about', until: '[data-settings-page="about"] #about' }
];

for (const { slug, until } of PAGES) {
	test(`phone: Settings › ${slug} fits in ${MAX_SCREENS} screens`, async ({ page }) => {
		await page.setViewportSize(PHONE);
		await page.goto(`/settings/${slug}`);
		const body = page.locator(until);
		await expect(body).toBeVisible();
		await expect(body.locator('[data-setting-row]').first()).toBeVisible();
		await page.evaluate(() => document.fonts.ready);

		const bottom = await body.evaluate((el) => {
			let y = el.getBoundingClientRect().bottom;
			for (let p = el.parentElement; p; p = p.parentElement) y += p.scrollTop;
			return y + window.scrollY;
		});
		if (SHOTS) await page.screenshot({ path: join(SHOTS, `${slug}-390.png`), fullPage: true });
		expect(bottom / PHONE.height, `${slug} is ${Math.round(bottom)}px tall`).toBeLessThanOrEqual(MAX_SCREENS);
	});
}
