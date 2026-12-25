import { expect, test, type Page } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const SOURCE = { ...session(0), name: 'long reply', bucket: 'done' };
const LONG = Array.from({ length: 300 }, (_, i) => `line ${i + 1}`).join('\n');

async function open(page: Page) {
	const t = Date.now() - 3000;
	await stubApi(page, [SOURCE], {
		conversation: () => [{ type: 'text', content: LONG, meta: false, ts: t, seq: 1 }]
	});
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await page.locator('[data-journey="composer"]').waitFor();
	return page.locator('.line.assistant').last();
}

test.describe('floating message actions on a long tapped message', () => {
	test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });

	test('float over a tapped message only while its action row is scrolled away, and work', async ({ page }) => {
		const line = await open(page);
		const float = page.getByTestId('float-line-actions');
		await test.step('not for a message that was not tapped', async () => {
			await page.locator('.conv').evaluate((el) => (el.scrollTop = el.scrollHeight / 2));
			await expect(float).toHaveCount(0);
		});
		await test.step('hidden once the action row is back in view or the message is deselected', async () => {
			await page.locator('.conv').evaluate((el) => (el.scrollTop = 0));
			await line.locator('.bubble').tap({ position: { x: 40, y: 40 } });
			await page.locator('.conv').evaluate((el) => (el.scrollTop = el.scrollHeight / 2));
			await expect(float).toBeVisible();

			await page.locator('.conv').evaluate((el) => (el.scrollTop = 0));
			await expect(line.locator('.lmeta')).toBeInViewport();
			await expect(float).toHaveCount(0);

			await page.locator('.conv').evaluate((el) => (el.scrollTop = el.scrollHeight / 2));
			await expect(float).toBeVisible();
			await page.locator('[data-journey="composer"] textarea').first().tap();
			await expect(float).toHaveCount(0);
		});
		await test.step('top-right of the visible part, and pressed there', async () => {
			await page.locator('.conv').evaluate((el) => (el.scrollTop = 0));
			await expect(float).toHaveCount(0);

			await line.locator('.bubble').tap({ position: { x: 40, y: 40 } });
			await page.locator('.conv').evaluate((el) => (el.scrollTop = el.scrollHeight / 2));

			await expect(float).toBeVisible();
			const conv = (await page.locator('.conv').boundingBox())!;
			const box = (await float.boundingBox())!;
			const lineBox = (await line.boundingBox())!;
			expect(box.y).toBeGreaterThanOrEqual(conv.y);
			expect(box.y).toBeLessThan(conv.y + 40);
			expect(box.x + box.width).toBeGreaterThan(lineBox.x + lineBox.width - 24);
			expect(box.x + box.width).toBeLessThanOrEqual(lineBox.x + lineBox.width + 1);
			await expect(line.locator('.lmeta')).not.toBeInViewport();

			const quote = float.getByRole('button', { name: 'Quote reply' });
			const q = (await quote.boundingBox())!;
			const hit = await page.evaluate(
				([x, y]) => document.elementFromPoint(x, y)?.closest('button')?.getAttribute('aria-label') ?? null,
				[q.x + q.width / 2, q.y + q.height / 2]
			);
			expect(hit).toBe(await quote.getAttribute('aria-label'));
			await quote.tap();
			await expect(page.locator('[data-journey="composer"] textarea').first()).toHaveValue(/> line 1\n> line 2\n/);
		});
	});
});
