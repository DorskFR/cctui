import { expect, test, type Page } from '@playwright/test';
import { stubDrawer, waitForDrawerOpen } from './drawer.fixture';
import { resize } from './tiles.fixture';

test.use({ isMobile: true, hasTouch: true, deviceScaleFactor: 3.5 });

test.beforeEach(({ page }) => stubDrawer(page));

const NARROW = { width: 360, height: 800 };

const SCROLLERS = ['html', '.panel-content', '.conv'];

type Probe = { selector: string; overflow: number; scrollLeft: number };

async function probe(page: Page, selectors: string[] = SCROLLERS): Promise<Probe[]> {
	return page.evaluate(
		(list) =>
			list.flatMap((selector) =>
				[...document.querySelectorAll(selector)].map((el) => ({
					selector,
					overflow: el.scrollWidth - el.clientWidth,
					scrollLeft: Math.round(el.scrollLeft)
				}))
			),
		selectors
	);
}

function expectNoHorizontalScroll(probes: Probe[]) {
	expect(probes.length).toBeGreaterThan(0);
	for (const p of probes) {
		expect(p.overflow, `${p.selector} scrollWidth exceeds clientWidth`).toBeLessThanOrEqual(1);
		expect(p.scrollLeft, `${p.selector} is scrolled sideways`).toBe(0);
	}
}

async function openSessions(page: Page, width: number) {
	await page.setViewportSize({ width, height: 800 });
	await page.goto('/sessions');
	await page.locator('[data-journey="search"]').waitFor();
}

async function openDrawer(page: Page, width: number) {
	await openSessions(page, width);
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
}

test('360px and 800px touch: the open drawer never scrolls sideways', async ({ page }) => {
	await openDrawer(page, 360);
	expectNoHorizontalScroll(await probe(page));
	await resize(page, { width: 800, height: 800 });
	expectNoHorizontalScroll(await probe(page));
});

test('412px touch: the open drawer never scrolls sideways, and what is tapped in it is hit', async ({ page }) => {
	await openSessions(page, 412);
	await test.step('every drawer in the list stays free of horizontal scroll', async () => {
		const titles = page.locator('[data-journey="session"] [data-journey="title"]');
		await titles.first().waitFor();
		const count = Math.min(await titles.count(), 3);
		expect(count).toBeGreaterThan(0);

		for (let i = 0; i < count; i++) {
			if (i) {
				await page.getByRole('button', { name: 'Back' }).first().click();
				await expect(page.locator('[data-journey="composer"]')).toHaveCount(0);
			}
			await titles.nth(i).click();
			await waitForDrawerOpen(page);
			expectNoHorizontalScroll(await probe(page));
		}
	});

	await test.step('the last header button hits 44px tall and 40px wide without a sideways scroll', async () => {
		await page.locator('[data-journey="header"]').waitFor();
		const button = page.locator('[data-journey="header"] button[aria-label]').last();
		const box = (await button.boundingBox())!;
		const label = await button.getAttribute('aria-label');

		const hit = await page.evaluate(
			({ box, label }) => {
				const cx = box.x + box.width / 2;
				const cy = box.y + box.height / 2;
				const hits = (x: number, y: number) =>
					document.elementFromPoint(x, y)?.closest('button')?.getAttribute('aria-label') === label;
				let top = box.y;
				let bottom = box.y + box.height;
				while (hits(cx, top - 1) && box.y - top < 32) top -= 1;
				while (hits(cx, bottom + 1) && bottom - (box.y + box.height) < 32) bottom += 1;
				let left = box.x;
				while (hits(left - 1, cy) && box.x - left < 32) left -= 1;
				let right = box.x + box.width;
				while (hits(right + 1, cy) && right - (box.x + box.width) < 32) right += 1;
				return { height: bottom - top, width: right - left, startReach: box.x - left };
			},
			{ box, label }
		);

		expect(hit.height).toBeGreaterThanOrEqual(43);
		expect(hit.width).toBeGreaterThanOrEqual(40);
		// More than the kit's tightest gap (--sp-1) would cover the previous button.
		expect(hit.startReach).toBeLessThanOrEqual(4);
		expectNoHorizontalScroll(await probe(page));
	});

	await test.step('tapping the centre of each line-action icon hits that icon', async () => {
		const line = page.locator('[data-journey="line"]').filter({ has: page.locator('[data-journey="line-actions"]') }).first();
		await line.scrollIntoViewIfNeeded();
		await line.tap({ position: { x: 4, y: 4 } });
		const cluster = line.locator('[data-journey="line-actions"]');
		await expect(cluster).toBeVisible();
		const buttons = cluster.locator('button');
		const count = await buttons.count();
		expect(count).toBeGreaterThan(1);

		for (let i = 0; i < count; i++) {
			const own = await buttons.nth(i).evaluate((el) => {
				const r = el.getBoundingClientRect();
				return document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2)?.closest('button') === el;
			});
			expect(own, `centre of line action ${i} hits a different element`).toBe(true);
		}
	});

	await test.step('tapping the composer does not pan the drawer sideways', async () => {
		const field = page.locator('[data-journey="composer"] textarea').first();
		await field.tap();
		await expect(field).toBeFocused();
		expectNoHorizontalScroll(await probe(page));
	});
});

test('360px touch: the sessions list and the spawn modal do not scroll sideways', async ({ page }) => {
	await openSessions(page, NARROW.width);
	expectNoHorizontalScroll(await probe(page, ['html']));

	await page.locator('[data-journey="new"]').first().click();
	await page.locator('[data-journey="spawn"]').waitFor();
	expectNoHorizontalScroll(await probe(page, ['html', '[data-journey="spawn"]']));
});

test('360px touch: the settings page does not scroll sideways', async ({ page }) => {
	await page.setViewportSize(NARROW);
	await page.goto('/settings');
	await page.waitForURL(/\/settings\/.+/);
	await page.locator('main.content').waitFor();
	expectNoHorizontalScroll(await probe(page, ['html', '.panel-content']));
});
