import { expect, test, type Page } from '@playwright/test';
import { NARROW, WIDE, openDrawer, rects } from './drawer-header.helpers';

const trailing = (page: Page) =>
	page.locator('[data-journey="header"] .dbar [data-tsu="Toolbar"] > button:not(:has([data-testid="provider-pill"]))');
const rowControls = (page: Page) =>
	page.locator('[data-journey="header"] .dbar [data-tsu="Toolbar"] > button');

for (const viewport of [WIDE, NARROW]) {
	// Back, Stop and ⋯; the provider pill rides the same row.
	const minControls = 3;

	test(`${viewport.width}px: the header controls line up, are square and stay inside the drawer`, async ({ page }) => {
		await openDrawer(page, viewport);

		await test.step('every trailing header control shares one height and top y', async () => {
			const controls = await rects(rowControls(page));
			expect(controls.length).toBeGreaterThanOrEqual(minControls + 1);
			for (const c of controls) console.log('control', c.label, JSON.stringify(c));

			expect([...new Set(controls.map((c) => Math.round(c.height)))]).toHaveLength(1);
			expect([...new Set(controls.map((c) => Math.round(c.y)))]).toHaveLength(1);
		});

		await test.step('every trailing header control is square and the same width', async () => {
			const controls = await rects(trailing(page));
			expect(controls.length).toBeGreaterThanOrEqual(minControls);
			for (const c of controls) console.log('control', c.label, JSON.stringify(c));

			expect([...new Set(controls.map((c) => Math.round(c.width)))]).toHaveLength(1);
			for (const c of controls) {
				expect(Math.round(c.width), `${c.label} is square`).toBe(Math.round(c.height));
			}
		});

		await test.step('the header action row never overflows the drawer', async () => {
			const bar = page.locator('[data-journey="header"] .dbar');
			await page.evaluate(() => document.fonts.ready);
			const snapshot = async () =>
				JSON.stringify({
					bar: await bar.boundingBox(),
					overflow: await bar.evaluate((el) => el.scrollWidth - el.clientWidth),
					controls: await rects(rowControls(page))
				});
			let previous = '';
			await expect
				.poll(async () => {
					const current = await snapshot();
					const settled = current === previous;
					previous = current;
					return settled;
				})
				.toBe(true);

			const { bar: barBox, overflow, controls } = JSON.parse(previous);
			expect(overflow).toBeLessThanOrEqual(1);
			for (const c of controls) {
				expect(c.x, c.label).toBeGreaterThanOrEqual(barBox.x - 0.5);
				expect(c.x + c.width, c.label).toBeLessThanOrEqual(barBox.x + barBox.width + 0.5);
			}
		});

		await test.step('Archive stays inline next to Stop', async () => {
			const header = page.locator('[data-journey="header"]');
			const stop = header.locator('[data-journey="stop"]');
			const archive = header.getByRole('button', { name: 'Archive' });
			await expect(archive).toBeVisible();
			const [s, a] = [await stop.boundingBox(), await archive.boundingBox()];
			expect(a!.x).toBeGreaterThan(s!.x);
			expect(a!.x + a!.width).toBeLessThanOrEqual(viewport.width);
		});
	});
}

test('the header of an idle drawer: ⋯, Back, Stop, Archive and renaming', async ({ page }) => {
	await openDrawer(page, WIDE);

	await test.step('the ⋯ menu is one button, so its tooltip cannot land on a sibling', async () => {
		const glyph = page.locator('[data-journey="actions"]');
		await expect(glyph).toHaveCount(1);
		await expect(glyph).toHaveAttribute('title', /.+/);
		expect(await glyph.locator('button').count()).toBe(0);

		const trigger = page.locator('[data-journey="header"] .dbar [aria-haspopup="menu"]');
		await expect(trigger).toHaveCount(1);
		expect(await trigger.evaluate((el) => el.tagName)).toBe('BUTTON');
		expect(await trigger.locator('button').count()).toBe(0);
	});

	await test.step('nothing covers the drawer: a point on Back hits Back, not the scrim', async () => {
		const back = page.locator('[data-journey="header"]').getByRole('button', { name: 'Back' });
		const box = (await back.boundingBox())!;
		const hit = await page.evaluate(
			([x, y]) => {
				const el = document.elementFromPoint(x, y);
				return { back: el?.closest('button')?.getAttribute('aria-label') ?? null, scrim: !!el?.closest('[data-tsu="Scrim"]') };
			},
			[box.x + box.width / 2, box.y + box.height / 2]
		);
		expect(hit).toEqual({ back: 'Back', scrim: false });
	});

	await test.step('an idle drawer keeps Stop and Archive inline, Archive also in ⋯, and renames from the title', async () => {
		const header = page.locator('[data-journey="header"]');
		await expect(header.locator('[data-journey="stop"]')).toBeVisible();
		await expect(header.getByRole('button', { name: 'Archive' })).toBeVisible();
		await header.locator('[data-journey="actions"]').click();
		await expect(page.getByRole('menuitem', { name: 'Archive' })).toBeVisible();
		await page.keyboard.press('Escape');
		await expect(page.getByRole('menuitem', { name: 'Archive' })).toBeHidden();
		await expect(header.getByRole('button', { name: 'Rename' })).toHaveCount(0);
		await header.locator('[data-journey="rename"]').click();
		await expect(header.getByRole('textbox', { name: 'Session name' })).toBeVisible();
	});
});

test('Stop turns its own square while the interrupt is in flight', async ({ page }) => {
	await openDrawer(page, WIDE);
	await page.route('**/api/v1/sessions/*/interrupt', () => {});
	const stop = page.locator('[data-journey="stop"]');
	await stop.click();
	await expect(stop.locator('svg.spin')).toHaveCount(1);
	await expect(stop.locator('svg')).toHaveCount(1);
	await expect(stop.locator('.btn-spinner')).toHaveCount(0);
	expect(await stop.locator('svg').evaluate((el) => getComputedStyle(el).animationName)).not.toBe('none');
});
