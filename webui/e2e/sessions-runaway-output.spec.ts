import { expect, test, type Page } from '@playwright/test';
import { visit } from './drawer.fixture';
import { session, stubApi } from './tiles.fixture';

const LONG = Array.from({ length: 400 }, (_, i) => `line ${i + 1}`).join('\n');
const t = Date.now() - 6000;
const text = (content: string, seq: number) => ({ type: 'text', content, meta: false, ts: t + seq * 1000, seq });
const done = (i: number, name: string) => ({ ...session(i), name, bucket: 'done' });

const TAGS = done(0, 'runaway tags');
const LATEST = done(3, 'long latest reply');
const OLDER = done(6, 'long older reply');
const CONVERSATIONS: Record<string, unknown[]> = {
	[TAGS.id]: [text(`Calling the tool.\n${'</function>\n'.repeat(500)}done`, 1)],
	[LATEST.id]: [text(LONG, 1)],
	[OLDER.id]: [
		text(LONG, 1),
		{ type: 'tool_call', tool: 'Bash', input: { command: 'true' }, ts: t + 2000, seq: 2 },
		text('Done.', 3)
	]
};

async function show(page: Page, source: typeof TAGS) {
	await visit(page, `/sessions/${source.id}`);
	await expect(page.locator('[data-journey="header"]')).toContainText(source.name);
	await page.locator('[data-journey="composer"]').waitFor();
}

test.describe('runaway assistant output', () => {
	test.use({ viewport: { width: 390, height: 844 } });

	test('identical closing tags collapse, the latest reply is never clamped, an older long one is', async ({ page }) => {
		await stubApi(page, [TAGS, LATEST, OLDER], { conversation: (id) => CONVERSATIONS[id] });
		await page.goto('/sessions');
		await page.locator('[data-journey="session"]').first().waitFor();
		await test.step('500 identical closing tags collapse into one muted line with a count', async () => {
			await show(page, TAGS);
			const bubble = page.locator('.bubble.assistant').last();

			await expect(bubble).toContainText('Calling the tool.');
			await expect(bubble).toContainText('done');
			const run = bubble.locator('.md-run');
			await expect(run).toHaveCount(1);
			await expect(run).toHaveText('×500');
			await expect(bubble.locator('.md-meta-tag', { hasText: '</function>' })).toHaveCount(1);
			expect((await bubble.innerText()).match(/<\/function>/g)).toHaveLength(1);
			expect((await bubble.boundingBox())!.height).toBeLessThan(200);
		});
		await test.step('the latest reply is never clamped, however long', async () => {
			await show(page, LATEST);
			const bubble = page.locator('.bubble.assistant').last();

			await expect(bubble).toContainText('line 400');
			await expect(bubble).not.toHaveClass(/clamped/);
			expect((await bubble.boundingBox())!.height).toBeGreaterThan(844);
			await expect(bubble.locator('xpath=following-sibling::button[1]')).toHaveCount(0);
			await page.locator('[data-journey="composer"] textarea').first().click();
			await expect(bubble).not.toHaveClass(/clamped/);
		});
		await test.step('an older long reply is clamped behind Show more', async () => {
			await show(page, OLDER);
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
});
