import { expect, test, type Page } from '@playwright/test';
import { session, stubApi, watch } from './tiles.fixture';

const SHOTS = process.env.MENU_SHOTS_DIR;
const pill = (page: Page) => page.locator('[data-journey="user-menu"]');
const nav = (page: Page) => page.getByRole('navigation', { name: 'Main navigation' }).first();
const lit = (page: Page) => pill(page).evaluate((el) => getComputedStyle(el).boxShadow !== 'none');

for (const { name, use } of [
	{ name: 'phone', use: { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true } },
	{ name: 'desktop', use: { viewport: { width: 1280, height: 800 } } }
]) {
	test.describe(name, () => {
		test.use(use);

		test('Settings opens from the user menu, whose button then stays marked', async ({ page }) => {
			const errors = watch(page);
			await stubApi(page, [session(0)]);
			await page.goto('/sessions');
			await expect(nav(page).locator('[data-journey="nav"]').first()).toBeVisible();
			await expect(page.locator('[data-journey="nav"][data-journey-key="settings"]')).toHaveCount(0);
			expect(await lit(page)).toBe(false);

			await pill(page).click();
			const item = page.getByRole('menuitem', { name: 'Settings' });
			await expect(item).toBeVisible();
			if (SHOTS) await page.screenshot({ path: `${SHOTS}/user-menu-${use.viewport.width}.png` });
			await item.click();
			await expect(page).toHaveURL(/\/settings\//);
			await expect.poll(() => lit(page)).toBe(true);
			await expect(item).toBeHidden();
			if (SHOTS) await page.screenshot({ path: `${SHOTS}/settings-open-${use.viewport.width}.png` });

			await nav(page).locator('[data-journey-key="sessions"]').click();
			await expect.poll(() => lit(page)).toBe(false);
			if (name === 'desktop')
				await test.step('the keyboard reaches it', async () => {
					await page.getByRole('button', { name: 'Account menu' }).focus();
					await page.keyboard.press('Enter');
					const item = page.getByRole('menuitem', { name: 'Settings' });
					await expect(item).toBeVisible();
					await page.keyboard.press('ArrowDown');
					for (let i = 0; i < 6 && !(await item.evaluate((el) => el === document.activeElement)); i++)
						await page.keyboard.press('ArrowDown');
					await page.keyboard.press('Enter');
					await expect(page).toHaveURL(/\/settings\//);
				});
			expect(errors).toEqual([]);
		});

		test('the welcome tour reaches Settings through it', async ({ page }) => {
			test.setTimeout(60_000);
			await stubApi(page, [session(0)]);
			await page.goto('/help');
			await page.locator('[data-journey="launch"][data-journey-key="welcome"]').first().click();
			const card = page.locator('journey-overlay .card');
			for (const title of ['Start here', 'The only number', 'The nav is', 'Sessions', 'Starting one', 'Where does the quota', 'Settings is in here']) {
				await expect(card.locator('h2')).toContainText(title, { timeout: 15_000 });
				if (title === 'Settings is in here') {
					await expect(page.getByRole('menuitem', { name: 'Settings' })).toBeVisible();
					if (SHOTS) await page.screenshot({ path: `${SHOTS}/tour-${use.viewport.width}.png` });
				}
				await card.locator('button.next').click();
			}
			await expect(card.locator('h2')).toContainText('Whose tokens?', { timeout: 15_000 });
			await expect(page).toHaveURL(/\/settings\//);
		});
	});
}
