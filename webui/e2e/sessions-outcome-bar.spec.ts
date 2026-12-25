import { expect, test } from '@playwright/test';
import { OUTCOME, bar, conversation, openOutcome, panel } from './outcome-bar.fixture';
import { resize } from './tiles.fixture';

const activity = (page: import('@playwright/test').Page) => page.locator('[data-journey="activity"]');

const VIEWPORTS = [
	{ width: 390, height: 844 },
	{ width: 1280, height: 900 }
];
for (const viewport of VIEWPORTS) {
	test.describe(`${viewport.width}px`, () => {
		test.use({ viewport, ...(viewport.width < 600 ? { isMobile: true, hasTouch: true } : {}) });

		test('the outcome replaces Idle on one line, at the height of Idle', async ({ page }) => {
			await openOutcome(page);
			await expect(bar(page)).toContainText('Done');
			await expect(activity(page)).not.toContainText('Idle');
			await expect(page.getByTestId('outcome-strip')).toHaveCount(0);
			await expect(page.getByTestId('outcome-inline')).toHaveCount(0);
			await page.screenshot({ path: test.info().outputPath(`bar-${viewport.width}-collapsed.png`) });
			const withOutcome = (await activity(page).boundingBox())?.height ?? 0;

			await test.step('Details opens the full outcome above the bar without horizontal overflow', async () => {
				await bar(page).getByRole('button', { name: 'Details' }).click();
				await expect(panel(page)).toBeVisible();
				await expect(panel(page)).toContainText(OUTCOME.headline);
				await expect(panel(page)).toContainText('registration-confirmation.html');
				const link = panel(page).getByRole('link');
				await expect(link).toHaveAttribute('target', '_blank');
				const p = await panel(page).boundingBox();
				const a = await activity(page).boundingBox();
				expect((p?.y ?? 0) + (p?.height ?? 0)).toBeLessThanOrEqual((a?.y ?? 0) + 1);
				const overflow = await panel(page).evaluate((el) => el.scrollWidth - el.clientWidth);
				expect(overflow).toBeLessThanOrEqual(0);
				const code = await panel(page)
					.locator('pre')
					.evaluateAll((els) => els.map((el) => el.scrollWidth - el.clientWidth));
				expect(code.length, 'the body carries a code block').toBeGreaterThan(0);
				for (const spill of code) expect(spill, 'code blocks wrap instead of scrolling').toBeLessThanOrEqual(0);
				const pageOverflow = await page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
				expect(pageOverflow).toBeLessThanOrEqual(0);

				await page.screenshot({ path: test.info().outputPath(`bar-${viewport.width}-details.png`) });
				await bar(page).getByRole('button', { name: 'Hide' }).click();
				await expect(panel(page)).toHaveCount(0);
			});

			await openOutcome(page, { events: conversation([{ type: 'text', content: '▷ User: and the templates?', meta: false, ts: Date.now() + 60_000, seq: 2 }]) });
			await expect(activity(page)).toContainText('Idle');
			await expect(bar(page)).toHaveCount(0);
			const idle = (await activity(page).boundingBox())?.height ?? 0;
			expect(Math.abs(withOutcome - idle)).toBeLessThanOrEqual(1);
		});
	});
}

test('needs input and failed take their own label', async ({ page }) => {
	await openOutcome(page, { outcome: { status: 'needs_input', headline: 'Which of the two migration plans should I apply on production?' } });
	for (const viewport of VIEWPORTS) {
		await resize(page, viewport);
		await expect(bar(page)).toContainText('Needs you');
		await expect(bar(page)).toHaveAttribute('data-tone', 'warn');
	}
	await openOutcome(page, { outcome: { status: 'failed', headline: 'The release build failed: the signing key is not available on this machine.' } });
	for (const viewport of VIEWPORTS) {
		await resize(page, viewport);
		await expect(bar(page)).toContainText('Failed');
		await expect(bar(page)).toHaveAttribute('data-tone', 'danger');
	}
});
