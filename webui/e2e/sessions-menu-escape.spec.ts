import { expect, test } from '@playwright/test';
import { SESSIONS, stubDrawer, waitForDrawerOpen } from './drawer.fixture';

const S = SESSIONS[1];
const OPEN = '[popover]:not([popover="manual"]):popover-open';

for (const width of [390, 1280])
	test(`one Escape closes the menu, the next one the conversation, at ${width}px`, async ({ page }) => {
		await page.setViewportSize({ width, height: 844 });
		await stubDrawer(page);
		await page.goto(`/sessions/${S.id}`);
		await waitForDrawerOpen(page);
		const conversation = page.locator('[data-journey="conversation"]');
		for (const name of ['Session details', 'More actions', 'Message categories', 'Session context'])
			await test.step(name, async () => {
				const button = conversation.getByRole('button', { name, exact: true });
				await button.click();
				await expect(page.locator(OPEN)).toHaveCount(1);
				// Where it is until a menu takes it, and most never do.
				await button.focus();
				await page.keyboard.press('Escape');
				await expect(page.locator(OPEN)).toHaveCount(0);
				await expect(conversation).toBeVisible();
				expect(page.url()).toContain(S.id);
			});
		await page.keyboard.press('Escape');
		await expect(conversation).toBeHidden();
	});
