import { expect, test, type Page } from '@playwright/test';
import { waitForDrawerOpen } from './drawer.fixture';
import { session, stubApi } from './tiles.fixture';

const SOURCE = { ...session(0), name: 'waiting for a yes', bucket: 'done' };
const QUESTION = 'The announcement is drafted.\n\n**Should I post it?**';

async function open(page: Page) {
	const frames: Record<string, unknown>[] = [];
	const ts = Date.now() - 3000;
	await stubApi(page, [SOURCE], {
		conversation: () => [
			{ type: 'text', content: '▷ User: draft the announcement', meta: false, ts, seq: 1 },
			{ type: 'text', content: QUESTION, meta: false, ts: ts + 1000, seq: 2 },
			{ type: 'turn_end', ts: ts + 1100, seq: 3 }
		]
	});
	await page.routeWebSocket('**/api/v1/ws', (ws) => {
		ws.onMessage((raw) => {
			const frame = JSON.parse(String(raw)) as Record<string, unknown>;
			frames.push(frame);
			if (frame.type === 'message' && frame.client_msg_id) {
				ws.send(
					JSON.stringify({
						type: 'message_ack',
						session_id: frame.session_id,
						client_msg_id: frame.client_msg_id,
						ok: true
					})
				);
			}
		});
	});
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
	return () => frames.filter((f) => f.type === 'message');
}

const row = (page: Page) => page.getByRole('group', { name: 'Quick replies' });
const box = (page: Page) => page.locator('[data-journey="composer"] textarea').first();

for (const { name, use, minHeight } of [
	{ name: 'desktop', use: { viewport: { width: 1536, height: 900 } }, minHeight: 24 },
	{ name: '390px', use: { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true }, minHeight: 44 }
]) {
	test.describe(`quick replies at ${name}`, () => {
		test.use(use);

		test('sit under the question, send "Yes" once and disappear', async ({ page }, info) => {
			const sent = await open(page);
			await expect(row(page)).toBeInViewport({ ratio: 1 });
			await page.screenshot({ path: info.outputPath(`quick-replies-${name}.png`) });
			const bubble = (await page.locator('.line.assistant .bubble').last().boundingBox())!;
			for (const label of ['Yes', 'No']) {
				const b = (await row(page).getByRole('button', { name: label, exact: true }).boundingBox())!;
				expect(b.y).toBeGreaterThanOrEqual(bubble.y + bubble.height);
				expect(b.height).toBeGreaterThanOrEqual(minHeight);
				expect(b.width).toBeGreaterThanOrEqual(minHeight);
			}

			await row(page).getByRole('button', { name: 'Yes', exact: true }).dblclick();
			await expect(row(page)).toHaveCount(0);
			await expect(page.locator('.line.user').last()).toContainText('Yes');
			await expect.poll(() => sent().length).toBe(1);
			expect(sent()[0]).toMatchObject({ session_id: SOURCE.id, content: 'Yes', followup: 'auto' });
			await expect(box(page)).toHaveValue('');
			expect(sent()).toHaveLength(1);
		});

		test('hide as soon as a reply is typed', async ({ page }) => {
			const sent = await open(page);
			await expect(row(page)).toBeVisible();
			await box(page).fill('n');
			await expect(row(page)).toHaveCount(0);
			expect(sent()).toHaveLength(0);
		});
	});
}
