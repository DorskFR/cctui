import { expect, test } from '@playwright/test';
import { stubDrawer } from './drawer.fixture';

test.beforeEach(({ page }) => stubDrawer(page));

const sub = (page: import('@playwright/test').Page, key: string) =>
	page.locator(`[data-journey="settings-section"][data-journey-key="${key}"]`);

test('the section links show which section is current and follow clicks and scrolling', async ({ page }) => {
	await page.setViewportSize({ width: 1280, height: 800 });
	await page.goto('/settings/appearance');
	const theme = sub(page, 'theme');
	const display = sub(page, 'conversation-display');
	await expect(theme).toHaveAttribute('aria-current', 'location');
	await expect(display).not.toHaveAttribute('aria-current');

	await display.click();
	await expect(page).toHaveURL(/#conversation-display$/);
	await expect(display).toHaveAttribute('aria-current', 'location');
	await expect(theme).not.toHaveAttribute('aria-current');
	const bar = await display.locator('.toc-sub').evaluate((el) => getComputedStyle(el).borderLeftColor);
	expect(bar).not.toBe('rgba(0, 0, 0, 0)');
	await expect(sub(page, 'theme')).toBeInViewport();
	await expect(page.locator('[data-journey="settings-nav"][data-journey-key="appearance"]')).toBeInViewport();
	await page.screenshot({ path: test.info().outputPath('after-display-click.png') });

	await theme.click();
	await expect(theme).toHaveAttribute('aria-current', 'location');
	await expect(display).not.toHaveAttribute('aria-current');

	await page.mouse.move(640, 400);
	await page.mouse.wheel(0, 2000);
	await expect(display).toHaveAttribute('aria-current', 'location');
	await page.mouse.wheel(0, -2000);
	await expect(theme).toHaveAttribute('aria-current', 'location');
});
