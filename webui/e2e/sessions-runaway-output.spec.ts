import { expect, test, type Page } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const SOURCE = { ...session(0), name: 'runaway source', bucket: 'done' };

async function open(page: Page, content: string) {
	await stubApi(page, [SOURCE], {
		conversation: () => [{ type: 'text', content, meta: false, ts: Date.now() - 1000, seq: 1 }]
	});
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await page.locator('[data-journey="composer"]').waitFor();
	return page.locator('.bubble.assistant').last();
}

test.describe('runaway assistant output', () => {
	test.use({ viewport: { width: 390, height: 844 } });

	test('500 identical closing tags collapse into one muted line with a count', async ({ page }) => {
		const bubble = await open(page, `Calling the tool.\n${'</function>\n'.repeat(500)}done`);

		await expect(bubble).toContainText('Calling the tool.');
		await expect(bubble).toContainText('done');
		const run = bubble.locator('.md-run');
		await expect(run).toHaveCount(1);
		await expect(run).toHaveText('×500');
		await expect(bubble.locator('.md-meta-tag', { hasText: '</function>' })).toHaveCount(1);
		expect((await bubble.innerText()).match(/<\/function>/g)).toHaveLength(1);
		expect((await bubble.boundingBox())!.height).toBeLessThan(200);
	});

	test('a very long reply is clamped behind Show more', async ({ page }) => {
		const lines = Array.from({ length: 400 }, (_, i) => `line ${i + 1}`).join('\n');
		const bubble = await open(page, lines);

		await expect(bubble).toHaveClass(/clamped/);
		expect((await bubble.boundingBox())!.height).toBeLessThanOrEqual(844 * 0.7 + 1);
		const toggle = bubble.locator('xpath=following-sibling::button[1]');
		await expect(toggle).toHaveText('Show more');
		await toggle.click();
		await expect(bubble).not.toHaveClass(/clamped/);
		expect((await bubble.boundingBox())!.height).toBeGreaterThan(844);
		await expect(toggle).toHaveText('Show less');
		await expect(toggle).toHaveAttribute('aria-expanded', 'true');
	});
});
