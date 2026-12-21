import { expect, test, type Locator, type Page } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const MACHINE = session(0);
const KEYBOARD_UP = { width: 360, height: 480 };
const KEYBOARD_DOWN = { width: 360, height: 780 };

const profile = {
	id: 'p0',
	user_id: 'u1',
	name: 'Daily',
	harness: 'claude-code',
	account_id: null,
	pool_id: null,
	no_account: false,
	model_alias: 'opus',
	effort: 'medium',
	permission_mode: 'auto',
	service_tier: null,
	context_items: [],
	sort_order: 1,
	created_at: '',
	updated_at: ''
};

async function stub(page: Page) {
	await stubApi(page, [MACHINE]);
	await page.route(
		(url) => url.pathname === '/api/v1/machines/resources',
		(route) =>
			route.fulfill({
				json: [
					{
						machine_id: MACHINE.machine_id,
						name: MACHINE.machine_name,
						display_name: MACHINE.machine_name,
						hue: null,
						liveness: 'online',
						last_seen_at: MACHINE.last_heartbeat,
						resources: null,
						updated_at: null
					}
				]
			})
	);
	await page.route(
		(url) => url.pathname.startsWith('/api/v1/profiles'),
		(route) => route.fulfill({ json: [profile] })
	);
}

async function openSpawn(page: Page, size: { width: number; height: number }) {
	await page.setViewportSize(size);
	await page.goto('/sessions');
	await page.getByRole('button', { name: 'New session' }).first().click();
	const dialog = page.locator('dialog[open]').first();
	await expect(dialog.locator('[data-journey="profiles"]')).toBeAttached();
	await dialog.evaluate((el) =>
		Promise.all(
			el
				.getAnimations({ subtree: true })
				.filter((a) => a.effect?.getComputedTiming().endTime !== Infinity)
				.map((a) => a.finished.catch(() => undefined))
		)
	);
	return dialog;
}

async function box(locator: Locator) {
	const b = await locator.boundingBox();
	if (!b) throw new Error('element has no bounding box');
	return b;
}

async function inViewport(locator: Locator, height: number) {
	await expect(locator).toBeVisible();
	const b = await box(locator);
	expect(b.y).toBeGreaterThanOrEqual(0);
	expect(b.y + b.height).toBeLessThanOrEqual(height);
}

const reminder = (dialog: Locator) => dialog.locator('[data-journey="footer-profile"]');
const footerFiles = (dialog: Locator) => dialog.locator('[data-journey="footer-files"]');

test('360x480: the footer repeats the account badge, the whole model name and + Files above a whole Launch row', async ({
	page
}) => {
	await stub(page);
	const dialog = await openSpawn(page, KEYBOARD_UP);

	await inViewport(reminder(dialog), KEYBOARD_UP.height);
	await expect(reminder(dialog).locator('[data-journey="account-badge"]')).toBeVisible();
	const model = reminder(dialog).locator('.reminder-model');
	await expect(model).toHaveText('Opus');
	const fit = await model.evaluate((el) => ({ scroll: el.scrollWidth, client: el.clientWidth }));
	expect(fit.client).toBeGreaterThan(0);
	expect(fit.scroll).toBeLessThanOrEqual(fit.client);
	await inViewport(footerFiles(dialog), KEYBOARD_UP.height);

	const launchButton = dialog.getByRole('button', { name: /^Launch/ });
	await inViewport(launchButton, KEYBOARD_UP.height);
	const launch = await box(launchButton);
	const clear = await box(dialog.getByRole('button', { name: 'Clear', exact: true }));
	const shown = await box(reminder(dialog));
	const mid = (b: { y: number; height: number }) => b.y + b.height / 2;
	expect(Math.abs(mid(launch) - mid(clear))).toBeLessThan(4);
	expect(shown.y + shown.height).toBeLessThanOrEqual(launch.y + 1);
	expect(launch.x + launch.width).toBeLessThanOrEqual(KEYBOARD_UP.width);
});

test('360x480: + Files in the footer attaches to the same list as the full row', async ({ page }) => {
	await stub(page);
	const dialog = await openSpawn(page, KEYBOARD_UP);

	await footerFiles(dialog)
		.locator('input[type="file"]')
		.setInputFiles({ name: 'notes.txt', mimeType: 'text/plain', buffer: Buffer.from('synthetic') });
	await expect(dialog.getByText('notes.txt')).toBeAttached();
});

test('360x480: tapping the reminder brings the profile picker into view', async ({ page }) => {
	await stub(page);
	const dialog = await openSpawn(page, KEYBOARD_UP);

	await reminder(dialog).click();
	await expect(dialog.locator('[data-journey="profiles"]')).toBeInViewport();
});

test('360x780: with the keyboard down the footer stays as it was', async ({ page }) => {
	await stub(page);
	const dialog = await openSpawn(page, KEYBOARD_DOWN);

	await expect(dialog.getByRole('button', { name: /^Launch/ })).toBeVisible();
	await expect(reminder(dialog)).toHaveCount(0);
	await expect(footerFiles(dialog)).toHaveCount(0);
});
