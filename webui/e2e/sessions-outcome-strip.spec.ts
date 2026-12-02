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
const SHORT_BODY = 'Every table migrated; row counts match the source database.';

const strip = (page: Page) => page.getByTestId('outcome-strip');
const inline = (page: Page) => page.getByTestId('outcome-inline');
const conv = (page: Page) => page.locator('.conv').first();

async function openDrawer(page: Page, opts: { body?: string; finalReply?: string } = {}) {
	const conversation = (id: string) => {
		const events = transcript(id);
		if (opts.finalReply)
			events.push({ type: 'text', content: opts.finalReply, meta: false, ts: Date.now() - 1_000, seq: events.length });
		return events;
	};
	await stubApi(page, [{ ...SOURCE, latest_outcome: { ...OUTCOME, body: opts.body ?? LONG_BODY } }], {
		conversation
	});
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

		test('the pinned strip is a one-line summary and leaves the conversation visible', async ({ page }) => {
			await openDrawer(page);
			await expect(strip(page)).toContainText('Result');
			await expect(strip(page)).not.toContainText('Paragraph 1');
			await expect(strip(page).locator('button[aria-expanded]')).toHaveCount(0);
			const box = await strip(page).boundingBox();
			expect(box?.height ?? Infinity).toBeLessThanOrEqual(40);
			const c = await conv(page).boundingBox();
			expect(c?.height ?? 0).toBeGreaterThan(viewport.height * 0.4);
		});

		test('the full outcome closes the transcript and scrolls with it', async ({ page }, info) => {
			await openDrawer(page);
			const card = conv(page).getByTestId('outcome-inline');
			await expect(card).toBeVisible();
			await expect(card).toContainText('Paragraph 30');
			await expect(card).toContainText('/tmp/migration/report-11.log');

			const after = await card.evaluate((el) => {
				const lines = el.closest('.conv')!.querySelectorAll('[data-journey="line"]');
				const last = lines[lines.length - 1];
				return !!last && (last.compareDocumentPosition(el) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
			});
			expect(after).toBe(true);

			await expect
				.poll(() => conv(page).evaluate((el) => el.scrollHeight - el.scrollTop - el.clientHeight))
				.toBeLessThanOrEqual(48);
			const inner = await card.evaluate((el) => el.scrollHeight - el.clientHeight);
			expect(inner).toBeLessThanOrEqual(1);
			await info.attach(`outcome-inline-${viewport.width}`, {
				body: await page.screenshot(),
				contentType: 'image/png'
			});

			await conv(page).evaluate((el) => {
				el.dispatchEvent(new WheelEvent('wheel', { deltaY: -100_000 }));
				el.scrollTop = 0;
			});
			await expect(card).not.toBeInViewport();
			await expect(page.getByRole('button', { name: 'Jump to bottom' })).toBeVisible();
			await expect(strip(page)).toBeVisible();
		});

		test('the inline outcome does not repeat a body the final reply already says', async ({ page }, info) => {
			await openDrawer(page, { body: SHORT_BODY, finalReply: `Done.\n\n${SHORT_BODY}` });
			await expect(inline(page)).toBeVisible();
			await expect(inline(page)).toContainText(OUTCOME.headline);
			await expect(inline(page).getByTestId('outcome-body')).toHaveCount(0);
			await expect(conv(page).getByText(SHORT_BODY)).toHaveCount(1);
			await info.attach(`outcome-inline-deduped-${viewport.width}`, {
				body: await page.screenshot(),
				contentType: 'image/png'
			});
		});

		test('a dismissed strip stays hidden after a reload; the inline outcome remains', async ({ page }) => {
			await openDrawer(page);
			await strip(page).getByRole('button', { name: 'Hide this outcome' }).click();
			await expect(strip(page)).toHaveCount(0);
			await page.reload();
			await waitForDrawerOpen(page);
			await expect(page.locator('[data-journey="conversation"]')).toBeVisible();
			await expect(inline(page)).toBeVisible();
			await expect(strip(page)).toHaveCount(0);
		});
	});
}
