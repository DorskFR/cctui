import { expect, test, type Locator, type Page } from '@playwright/test';
import { ALL_FEATURES } from '../src/lib/features.fixture';
import { session, stubApi } from './tiles.fixture';

// Keeps the Instance sections this spec does not stub from calling their endpoints.
const OFF = ['self_update', 'child_sessions', 'voice', 'plugins', 'uploads', 'profiles'];
const SCOPES = ['read', 'spawn', 'dispatch', 'enroll', 'admin'];
const LONG = 'review bot for the nightly integration pipeline, second runner, with an even longer tail';

const key = (id: string, label: string, kind = 'user') => ({
	id,
	label,
	key_preview: `cctui_u_${id}…0000`,
	kind,
	created_at: '2026-01-01T00:00:00Z',
	expires_at: null,
	revoked_at: null,
	last_used_at: null,
	scopes: ['read']
});
const KEYS = [key('k1', 'sign-in'), key('k2', LONG), key('k3', 'laptop'), key('k4', 'workbench', 'machine')];

async function stubServer(page: Page) {
	await stubApi(page, [session(0)]);
	await page.route('**/api/v1/**', async (route) => {
		const path = new URL(route.request().url()).pathname.replace('/api/v1', '');
		const json = (body: unknown) => route.fulfill({ json: body });
		if (path === '/me')
			return json({
				role: 'admin',
				user_id: 'u-me',
				user_name: 'admin',
				machine_id: null,
				scopes: SCOPES,
				token_preview: 'cctui_u_test',
				can_provision: true,
				sign_in: true,
				full_scopes: true,
				key_expires_at: null
			});
		if (path === '/capabilities')
			return json({
				langfuse: { available: false, host: null, public_host: null, project_id: null },
				distribution: 'full',
				workspace: true,
				experimental: false,
				features: ALL_FEATURES.filter((f) => !OFF.includes(f)),
				switchable: ALL_FEATURES
			});
		if (path === '/admin/storage') return route.fulfill({ status: 403, json: { error: 'admin token required' } });
		if (path === '/admin/instance/upstream-hosts') return json({ hosts: [], source: 'default', env: [], managed: [] });
		if (path === '/admin/instance/event-retention') return json({ days: 90, default_days: 90, source: 'default' });
		if (path === '/admin/users')
			return json([
				{
					id: 'u-me',
					name: 'admin',
					created_at: '2026-01-01T00:00:00Z',
					revoked_at: null,
					disabled_at: null,
					can_dispatch: true,
					last_seen_at: null
				}
			]);
		if (path === '/users/u-me/acls') return json({ user_id: 'u-me', scopes: SCOPES });
		if (path === '/users/u-me/keys') return json(KEYS);
		if (path === '/admin/users/u-me/passkeys') return json({ passkeys: [] });
		if (path === '/admin/users/u-me/dispatch-policy') return json(null);
		if (path === '/me/hidden-owners') return json({ owners: [] });
		return route.fallback();
	});
}

const box = async (l: Locator) => {
	const b = await l.boundingBox();
	expect(b, 'element is laid out').not.toBeNull();
	return b as { x: number; y: number; width: number; height: number };
};
const overlaps = (a: { x: number; y: number; width: number; height: number }, b: typeof a) =>
	a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;

async function expectOneHeaderRow(card: Locator, selecting: boolean) {
	const label = await box(card.locator('[data-part="key-label"]'));
	const firstLine = { top: label.y - 6, bottom: label.y + 30 };
	const parts = [card.locator('.glyph'), card.getByRole('button', { name: 'Edit scopes' })];
	if (selecting) parts.push(card.locator('[data-part="pick"]'));
	for (const part of parts) {
		const b = await box(part);
		expect(b.width).toBeGreaterThan(4);
		const mid = b.y + b.height / 2;
		expect(mid).toBeGreaterThan(firstLine.top);
		expect(mid).toBeLessThan(firstLine.bottom);
	}
}

const SHOTS = process.env.L4_SHOTS;
const shot = async (page: Page, name: string) => {
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/after3-keys-390-${name}.png` });
};

test.beforeEach(async ({ page }) => {
	await page.setViewportSize({ width: 390, height: 844 });
});

test('at 390px a long key label wraps beside its icon and actions, and the selection bar clears the sheet footer', async ({
	page
}) => {
	await stubServer(page);
	await page.goto('/settings/instance#instance-users-list');
	const sheet = page.locator('dialog[open]');
	await sheet.locator('[data-journey="user"][data-journey-key="admin"]').click();

	const card = sheet.locator('tbody tr[data-part="row"]').filter({ hasText: 'review bot' });
	await expect(card).toBeVisible();
	await expectOneHeaderRow(card, false);
	await shot(page, 'normal');

	await sheet.locator('[data-journey="select-keys"]').click();
	await expect(card.locator('[data-part="pick"]')).toBeVisible();
	await expectOneHeaderRow(card, true);

	const pick = card.locator('[data-part="pick"]');
	await pick.locator('.box').click();
	await expect(pick.locator('input')).toBeChecked();
	await pick.locator('.box').click();
	await expect(pick.locator('input')).not.toBeChecked();
	await pick.locator('.box').click();
	await expect(pick.locator('input')).toBeChecked();
	const bar = sheet.locator('[data-part="selection-bar"]');
	await expect(bar).toBeInViewport();
	const done = sheet.locator('.sheet-foot').getByRole('button', { name: 'Done', exact: true });
	await expect(done).toBeVisible();
	expect(overlaps(await box(bar), await box(done))).toBe(false);
	await shot(page, 'select');
});
