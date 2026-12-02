import { type Locator, type Page, expect, test } from '@playwright/test';
import { session, stubApi, watch } from './tiles.fixture';

const SESSIONS = [session(1), session(2)];
const [A] = SESSIONS;
const RECONNECT_SCREEN_AFTER_MS = 3 * 60_000;

const reconnectToast = (page: Page) => page.locator('.toast[data-status]').filter({ hasText: 'Reconnecting…' });

async function openWithSwitchableServer(page: Page) {
	const server = { down: false };
	await stubApi(page, SESSIONS);
	await page.route('**/api/v1/**', (route) =>
		server.down ? route.fulfill({ status: 503, body: 'Service Unavailable' }) : route.fallback()
	);
	await page.goto('/sessions?view=list');
	const row = page.locator(`[data-session-id="${A.id}"]`);
	await row.waitFor();
	await row.evaluate((el) => {
		el.dataset.mounted = 'original';
	});
	const answered = { version: 0 };
	page.on('requestfinished', (r) => {
		if (new URL(r.url()).pathname === '/api/v1/version') answered.version++;
	});
	return {
		server,
		answered,
		row,
		toast: reconnectToast(page),
		screen: page.getByTestId('maintenance-screen')
	};
}

test('losing the server keeps the page under a reconnecting toast, and coming back drops it', async ({
	page
}) => {
	test.setTimeout(90_000);
	const errors = watch(page);
	const { server, answered, row, toast, screen } = await openWithSwitchableServer(page);

	// The refused socket reports a failure; the /version probe it triggers keeps the page up.
	await expect.poll(() => answered.version, { timeout: 20_000 }).toBeGreaterThan(0);
	await expect(toast).toHaveCount(0);
	await expect(screen).toHaveCount(0);

	server.down = true;
	await expect(toast).toBeVisible({ timeout: 20_000 });
	await expect(toast).toHaveCount(1);
	await expect(toast).not.toContainText('Retrying…');
	await expect(toast.getByRole('button', { name: 'Retry' })).toBeVisible();
	await expect(screen).toHaveCount(0);
	await expect(row).toHaveAttribute('data-mounted', 'original');

	server.down = false;
	await expect(toast).toHaveCount(0, { timeout: 40_000 });
	await expect(row).toHaveAttribute('data-mounted', 'original');
	expect(new URL(page.url()).pathname).toBe('/sessions');
	expect(errors.filter((e) => !e.includes('503'))).toEqual([]);
});

function overlaps(a: { x: number; y: number; width: number; height: number }, b: typeof a): boolean {
	return a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;
}

async function box(l: Locator) {
	const b = await l.boundingBox();
	if (!b) throw new Error('no bounding box');
	return b;
}

async function onTop(page: Page, toast: Locator): Promise<boolean> {
	const b = await box(toast);
	return page.evaluate(
		([x, y]) => !!document.elementFromPoint(x, y)?.closest('.toast[data-status]'),
		[b.x + b.width / 2, b.y + b.height / 2]
	);
}

test('at phone width the reconnect toast is one row, clear of the header and nav, counts down in place and stays above a modal', async ({
	page
}) => {
	test.setTimeout(90_000);
	await page.setViewportSize({ width: 390, height: 844 });
	const { server, toast } = await openWithSwitchableServer(page);

	server.down = true;
	await expect(toast).toBeVisible({ timeout: 20_000 });
	await expect(toast).toContainText(/next retry in \d+ s/, { timeout: 20_000 });

	const t = await box(toast);
	for (const chrome of [page.locator('header.hd'), page.locator('nav.nav')]) {
		for (const el of await chrome.all()) {
			if (!(await el.isVisible())) continue;
			expect(overlaps(t, await box(el))).toBe(false);
		}
	}
	const msg = await box(toast.locator('.msg'));
	const retry = await box(toast.getByRole('button', { name: 'Retry' }));
	expect(Math.abs(msg.y + msg.height / 2 - (retry.y + retry.height / 2))).toBeLessThan(4);
	expect(t.height).toBeLessThan(retry.height * 2);

	await toast.evaluate((el) => {
		el.dataset.mounted = 'original';
	});
	const first = await toast.locator('.detail').textContent();
	await expect(toast.locator('.detail')).not.toHaveText(first ?? '', { timeout: 10_000 });
	await expect(toast).toHaveAttribute('data-mounted', 'original');

	await page.evaluate(() => {
		const d = document.createElement('dialog');
		d.dataset.testid = 'probe-modal';
		d.style.inset = '0';
		d.style.width = '100vw';
		d.style.height = '100vh';
		d.style.maxWidth = 'none';
		d.style.maxHeight = 'none';
		document.body.appendChild(d);
		d.showModal();
	});
	await expect(page.locator('dialog[open][data-testid="probe-modal"]')).toBeVisible();
	await expect(toast).toBeVisible();
	await expect.poll(() => onTop(page, toast)).toBe(true);

	server.down = false;
	await expect(toast).toHaveCount(0, { timeout: 40_000 });
});

test('a fresh load with no server shows the full-page screen', async ({ page }) => {
	await stubApi(page, SESSIONS);
	await page.route('**/api/v1/**', (route) => route.fulfill({ status: 503, body: 'Service Unavailable' }));
	await page.goto('/sessions?view=list');
	const screen = page.getByTestId('maintenance-screen');
	await expect(screen).toBeVisible({ timeout: 20_000 });
	await expect(screen).toContainText('cctui is starting up or under maintenance');
	await expect(reconnectToast(page)).toHaveCount(0);
});

test('staying down past the threshold escalates the toast to the full-page screen', async ({ page }) => {
	test.setTimeout(90_000);
	await page.clock.install();
	const { server, row, toast, screen } = await openWithSwitchableServer(page);

	server.down = true;
	await expect(toast).toBeVisible({ timeout: 20_000 });
	await page.clock.fastForward(RECONNECT_SCREEN_AFTER_MS);
	await expect(screen).toBeVisible({ timeout: 10_000 });
	await expect(toast).toHaveCount(0);

	server.down = false;
	await expect(screen).toHaveCount(0, { timeout: 45_000 });
	await expect(row).toBeVisible();
	expect(new URL(page.url()).pathname).toBe('/sessions');
});
