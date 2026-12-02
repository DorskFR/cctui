import { expect, test, type Page } from '@playwright/test';
import { waitForDrawerOpen } from './drawer.fixture';
import { session, stubApi, transcript } from './tiles.fixture';

const SOURCE = session(0);
const LONG_BODY = Array.from(
	{ length: 30 },
	(_, i) => `Paragraph ${i + 1}: the migration ran, every table was checked and the report is attached below.`
).join('\n\n');
const OUTCOME = {
	id: 'o-long',
	session_id: SOURCE.id,
	status: 'result',
	headline: 'Migrated every table and verified the row counts against the source database',
	body: LONG_BODY,
	evidence: Array.from({ length: 12 }, (_, i) => `/tmp/migration/report-${i}.log`),
	source: 'tool',
	created_at: new Date().toISOString()
};

const strip = (page: Page) => page.getByTestId('outcome-strip');
const toggle = (page: Page) => strip(page).locator('button[aria-expanded]');
const detail = (page: Page) => page.getByTestId('outcome-detail');

async function openDrawer(page: Page) {
	await stubApi(page, [{ ...SOURCE, latest_outcome: OUTCOME }], { conversation: transcript });
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
	await strip(page).waitFor();
}

for (const viewport of [
	{ width: 390, height: 844 },
	{ width: 1536, height: 900 }
]) {
	test.describe(`${viewport.width}px`, () => {
		test.use({ viewport, ...(viewport.width < 600 ? { isMobile: true, hasTouch: true } : {}) });

		test('a long outcome is a one-line strip and leaves the conversation visible', async ({ page }, info) => {
			await openDrawer(page);
			await expect(toggle(page)).toHaveAttribute('aria-expanded', 'false');
			await expect(strip(page)).toContainText('Result');
			await expect(detail(page)).toBeHidden();
			const box = await strip(page).boundingBox();
			expect(box?.height ?? Infinity).toBeLessThanOrEqual(40);
			const conv = await page.locator('.conv').first().boundingBox();
			expect(conv?.height ?? 0).toBeGreaterThan(viewport.height * 0.4);
			await info.attach(`outcome-collapsed-${viewport.width}`, {
				body: await page.screenshot(),
				contentType: 'image/png'
			});
		});

		test('expanded, the outcome is height-capped and scrolls inside', async ({ page }, info) => {
			await openDrawer(page);
			await toggle(page).click();
			await expect(detail(page)).toBeVisible();
			await expect(detail(page)).toContainText('Paragraph 30');
			const d = await detail(page).evaluate((el) => ({
				height: el.getBoundingClientRect().height,
				overflows: el.scrollHeight > el.clientHeight
			}));
			expect(d.height).toBeLessThanOrEqual(viewport.height * 0.32 + 1);
			expect(d.overflows).toBe(true);
			await info.attach(`outcome-expanded-${viewport.width}`, {
				body: await page.screenshot(),
				contentType: 'image/png'
			});
			await page.reload();
			await waitForDrawerOpen(page);
			await expect(toggle(page)).toHaveAttribute('aria-expanded', 'true');
		});

		test('a dismissed outcome stays hidden after a reload', async ({ page }) => {
			await openDrawer(page);
			await strip(page).getByRole('button', { name: 'Hide this outcome' }).click();
			await expect(strip(page)).toHaveCount(0);
			await page.reload();
			await waitForDrawerOpen(page);
			await expect(page.locator('[data-journey="conversation"]')).toBeVisible();
			await expect(strip(page)).toHaveCount(0);
		});
	});
}
