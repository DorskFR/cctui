import { expect, test } from '@playwright/test';
import { bar, openOutcome, panel } from './outcome-bar.fixture';

for (const viewport of [
	{ width: 390, height: 844 },
	{ width: 1280, height: 900 }
]) {
	test.describe(`${viewport.width}px`, () => {
		test.use({ viewport, ...(viewport.width < 600 ? { isMobile: true, hasTouch: true } : {}) });

		test('screenshots the outcome bar collapsed and with Details open', async ({ page }) => {
			await openOutcome(page);
			await expect(bar(page)).toBeVisible();
			await page.screenshot({ path: test.info().outputPath(`bar-${viewport.width}-collapsed.png`) });
			await bar(page).getByRole('button', { name: 'Details' }).click();
			await expect(panel(page)).toBeVisible();
			await page.screenshot({ path: test.info().outputPath(`bar-${viewport.width}-details.png`) });
		});
	});
}
