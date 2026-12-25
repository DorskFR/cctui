import { expect, test } from '@playwright/test';
import { SESSIONS, stubDrawer } from './drawer.fixture';

const SHOTS = process.env.SETTINGS_SHOTS_DIR;

test('a message sent without a connection is there after a reload, red, with Retry', async ({ page }) => {
	await page.setViewportSize({ width: 390, height: 844 });
	await stubDrawer(page);
	await page.routeWebSocket(/\/api\/v1\/ws/, (ws) => ws.close());
	await page.goto(`/sessions/${SESSIONS[0].id}`);
	const composer = page.getByRole('textbox').last();
	await composer.fill('ship the nightly build');
	await composer.press('Control+Enter');
	const bubble = page.getByText('ship the nightly build');
	await expect(bubble).toBeVisible();
	await expect(composer).toHaveValue('');

	await page.reload();
	await expect(bubble).toBeVisible({ timeout: 20_000 });
	await expect(page.getByText('Not delivered')).toBeVisible();
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/unsent-390.png` });
	await expect(page.getByRole('button', { name: /resend|retry/i })).toBeVisible();
});
