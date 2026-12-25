import { expect, test, type WebSocketRoute } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const SOURCE = session(0);
const URL =
	'https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c250a&response_type=code&state=Qm8vT2xR';

test.use({ viewport: { width: 390, height: 844 }, permissions: ['clipboard-read', 'clipboard-write'] });

test('a sign-in link printed in a terminal nobody opened shows as a card', async ({ page }) => {
	await stubApi(page, [SOURCE]);
	await page.routeWebSocket('**/api/v1/ws', (ws: WebSocketRoute) => {
		ws.onMessage((raw) => {
			const msg = JSON.parse(String(raw)) as Record<string, unknown>;
			if (msg.type === 'subscribe' && msg.session_id === SOURCE.id) {
				ws.send(JSON.stringify({ type: 'sign_in_link', session_id: SOURCE.id, url: URL }));
			}
		});
	});
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();

	const card = page.getByTestId('signin-link-card');
	await expect(card).toBeVisible();
	await expect(card).toContainText('claude.com');
	const open = card.getByRole('link');
	await expect(open).toHaveAttribute('href', URL);
	await expect(open).toHaveAttribute('rel', 'noopener noreferrer');
	await card.getByRole('button', { name: 'Copy', exact: true }).click();
	expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(URL);

	const box = await card.boundingBox();
	expect(box!.x).toBeGreaterThanOrEqual(0);
	expect(box!.x + box!.width).toBeLessThanOrEqual(390);

	await card.locator('button').first().click();
	await expect(card).toHaveCount(0);
});
