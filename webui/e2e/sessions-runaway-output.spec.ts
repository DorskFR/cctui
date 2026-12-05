import { expect, test, type Page } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const SOURCE = { ...session(0), name: 'runaway source', bucket: 'done' };

async function open(page: Page, content: string, after?: string) {
	const t = Date.now() - 3000;
	const events: Record<string, unknown>[] = [{ type: 'text', content, meta: false, ts: t, seq: 1 }];
	if (after)
		events.push(
			{ type: 'tool_call', tool: 'Bash', input: { command: 'true' }, ts: t + 1000, seq: 2 },
			{ type: 'text', content: after, meta: false, ts: t + 2000, seq: 3 }
		);
	await stubApi(page, [SOURCE], { conversation: () => events });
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

	const LONG = Array.from({ length: 400 }, (_, i) => `line ${i + 1}`).join('\n');

	test('the latest reply is never clamped, however long', async ({ page }) => {
		const bubble = await open(page, LONG);

		await expect(bubble).toContainText('line 400');
		await expect(bubble).not.toHaveClass(/clamped/);
		expect((await bubble.boundingBox())!.height).toBeGreaterThan(844);
		await expect(bubble.locator('xpath=following-sibling::button[1]')).toHaveCount(0);
		await page.locator('[data-journey="composer"] textarea').first().click();
		await expect(bubble).not.toHaveClass(/clamped/);
	});

	test('an older long reply is clamped behind Show more', async ({ page }) => {
		await open(page, LONG, 'Done.');
		const bubble = page.locator('.bubble.assistant').first();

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
