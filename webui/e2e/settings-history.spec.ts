import { expect, test } from '@playwright/test';
import { stubDrawer } from './drawer.fixture';
import { resize } from './tiles.fixture';

const SHOTS = process.env.SETTINGS_SHOTS_DIR;

test('an earlier version of the settings is listed at 390 and 1280, and put back', async ({ page }) => {
	await page.setViewportSize({ width: 390, height: 844 });
	await stubDrawer(page);
	const versions = Array.from({ length: 24 }, (_, i) => ({
		id: 100 - i,
		saved_at: new Date(Date.UTC(2026, 11, 24, 20 - i, 31)).toISOString(),
		replaced_at: new Date(Date.UTC(2026, 11, 24, 21 - i, 2)).toISOString(),
		bytes: 12_345 - i * 401
	}));
	await page.route('**/api/v1/settings/history', (r) => r.fulfill({ json: { versions } }));
	let restored = '';
	await page.route('**/api/v1/settings/history/*/restore', (r) => {
		restored = `${r.request().method()} ${new URL(r.request().url()).pathname}`;
		return r.fulfill({ json: { version: 1, revision: 'r2', data: { sessionList: { sort: 'name' } } } });
	});

	await page.goto('/settings/about');
	const opener = page.getByRole('button', { name: 'Earlier versions' });
	await opener.scrollIntoViewIfNeeded();
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/history-row-390.png` });
	await opener.focus();
	await page.keyboard.press('Enter');
	const list = page.locator('[data-settings-history] li');
	await expect(list).toHaveCount(24);
	await expect(list.first()).toContainText('12.1 KB');
	for (const width of [390, 1280]) {
		await resize(page, { width, height: 844 });
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/history-list-${width}.png` });
		const row = await list.first().boundingBox();
		expect((row?.x ?? 0) + (row?.width ?? 999)).toBeLessThanOrEqual(width);
		await list.nth(1).getByRole('button').click({ trial: true });
	}

	await list.nth(1).getByRole('button').click();
	await expect(page.locator('[data-settings-history]')).toHaveCount(0);
	expect(restored).toBe('POST /api/v1/settings/history/99/restore');
});
