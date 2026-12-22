import { expect, test } from '@playwright/test';
import { stubDrawer, waitForDrawerOpen } from './drawer.fixture';

test.use({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });

test.beforeEach(async ({ page }) => {
	await stubDrawer(page);
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
});

test('toolbar icons stay centred when their labels are hidden', async ({ page }) => {
	for (const name of ['Assistant', 'User', 'Tools', 'Message categories', 'Session context', 'Pinned messages']) {
		const offset = await page
			.locator('.toolbar')
			.getByRole('button', { name, exact: true })
			.evaluate((button) => {
				const middle = (el: Element) => {
					const box = el.getBoundingClientRect();
					return box.top + box.height / 2;
				};
				return Math.abs(middle(button.querySelector('svg')!) - middle(button));
			});
		expect(offset, name).toBeLessThanOrEqual(1);
	}
});

test('each quick filter shows its own role colour', async ({ page }) => {
	const colours = await page
		.locator('[data-journey="quick"][aria-pressed="true"]')
		.evaluateAll((all) => all.map((el) => getComputedStyle(el).color));
	expect(colours.length).toBeGreaterThan(1);
	expect(new Set(colours).size).toBe(colours.length);
});
