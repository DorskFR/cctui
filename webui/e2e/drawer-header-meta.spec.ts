import { expect, test } from '@playwright/test';
import { NARROW, TINY, openDrawer, pageOverflow } from './drawer-header.helpers';
import { resize } from './tiles.fixture';

test('the header of a narrow drawer and its details popover fit', async ({ page }) => {
	await openDrawer(page, NARROW);
	for (const viewport of [NARROW, TINY]) {
		const w = viewport.width;
		await resize(page, viewport);

		await test.step(`${w}px: the drawer header never scrolls the page sideways`, async () => {
			expect(await pageOverflow(page)).toBeLessThanOrEqual(1);

			await page.locator('[data-journey="head-details"]').click();
			await expect(page.locator('.metapop')).toBeVisible();
			expect(await pageOverflow(page)).toBeLessThanOrEqual(1);
			await page.locator('[data-journey="head-details"]').click();
			await expect(page.locator('.metapop')).toBeHidden();
		});

		await test.step(`${w}px: the logo trigger and its popover stay inside the viewport`, async () => {
			const trigger = page.locator('[data-journey="head-details"]');
			await expect(trigger).toBeVisible();
			const head = (await page.locator('[data-journey="header"]').boundingBox())!;
			const t = (await trigger.boundingBox())!;
			expect(t.x).toBeGreaterThanOrEqual(-0.5);
			expect(t.x + t.width).toBeLessThanOrEqual(viewport.width + 0.5);
			expect(t.y).toBeGreaterThanOrEqual(head.y - 0.5);
			expect(t.y + t.height).toBeLessThanOrEqual(head.y + head.height + 0.5);

			await trigger.click();
			const panel = page.locator('.metapop');
			await expect(panel).toBeVisible();
			const p = (await panel.boundingBox())!;
			expect(p.x).toBeGreaterThanOrEqual(-0.5);
			expect(p.x + p.width).toBeLessThanOrEqual(viewport.width + 0.5);
			expect(p.y).toBeGreaterThanOrEqual(-0.5);
			expect(p.y + p.height).toBeLessThanOrEqual(viewport.height + 0.5);
			await page.locator('[data-journey="head-details"]').click();
			await expect(page.locator('.metapop')).toBeHidden();
		});

		await test.step(`${w}px: the pill keeps logo and context, the rest lives behind it`, async () => {
			const pill = page.locator('[data-journey="head-details"]');
			await expect(pill.locator('.adapter')).toBeVisible();
			await expect(pill.getByTestId('provider-pill-model')).toHaveCount(0);
			await expect(pill.getByTestId('provider-pill-cost')).toHaveCount(0);

			await pill.click();
			await expect(page.locator('.metapop .mp-grid')).toBeVisible();
			await expect(page.locator('.metapop .mp-grid .mp-num')).not.toHaveCount(0);
			await pill.click();
			await expect(page.locator('.metapop')).toBeHidden();
		});
	}
});
