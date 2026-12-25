import { expect, test, type Page } from '@playwright/test';
import { ALL_FEATURES } from '../src/lib/features.fixture';
import { visit } from './drawer.fixture';
import { resize, session, stubApi } from './tiles.fixture';

// Keeps the Instance sections this spec does not stub from calling their endpoints.
const OFF = ['self_update', 'child_sessions', 'voice', 'plugins', 'uploads', 'profiles'];
const now = new Date().toISOString();
const userRow = (id: string, name: string) => ({
	id,
	name,
	created_at: now,
	revoked_at: null,
	disabled_at: null,
	can_dispatch: true,
	last_seen_at: null
});
const DISPATCHER = {
	id: 'd1',
	name: 'acme-kube',
	kind: 'kubernetes',
	key_preview: 'cctui_d_…',
	last_seen_at: now,
	enabled: true,
	default_account: null,
	default_pool: null,
	key_expires_at: null
};
const NEW_KEY = 'cctui_u_fresh_secret';

/** Serves the API as `role` and returns every call to an endpoint the two panels read. */
async function stubServer(page: Page, role: 'admin' | 'user'): Promise<string[]> {
	const calls: string[] = [];
	await stubApi(page, [session(0)]);
	await page.route('**/api/v1/**', async (route) => {
		const req = route.request();
		const path = new URL(req.url()).pathname.replace('/api/v1', '');
		const json = (body: unknown) => route.fulfill({ json: body });
		if (path.startsWith('/admin/') || path === '/users' || path === '/dispatchers') calls.push(`${req.method()} ${path}`);
		if (path === '/me')
			return json({
				role,
				user_id: 'u-me',
				user_name: 'alice',
				machine_id: null,
				scopes: ['read'],
				token_preview: 'cctui_u_test'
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
		if (path === '/admin/users' && req.method() === 'POST') return json({ id: 'u-new', name: 'carol', key: NEW_KEY });
		if (path === '/admin/users') return json([userRow('u-me', 'alice'), userRow('u-bob', 'bob')]);
		if (path === '/dispatchers') return json([DISPATCHER]);
		if (path === '/me/hidden-owners') return json({ owners: [] });
		if (path.endsWith('/acls')) return json({ user_id: 'u-me', scopes: ['read'] });
		if (path.endsWith('/passkeys')) return json({ passkeys: [] });
		return route.fallback();
	});
	return calls;
}

const pane = (page: Page, slug: string) => page.locator(`[data-settings-page="${slug}"]`);
const nav = (page: Page, slug: string) =>
	page.locator(`nav.toc [data-journey="settings-nav"][data-journey-key="${slug}"]`);
const bob = (page: Page) => pane(page, 'users').locator('[data-journey="user"][data-journey-key="bob"]');
const worker = (page: Page) => pane(page, 'dispatchers').getByText('acme-kube');

test('users and dispatchers are pages, not sheets, and fit the width', async ({ page }) => {
	await page.setViewportSize({ width: 390, height: 844 });
	await stubServer(page, 'admin');
	const overflow = () =>
		page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
	await page.goto('/settings/users');
	for (const width of [390, 1280])
		await test.step(`${width}px`, async () => {
			await resize(page, { width, height: 844 });
			await visit(page, '/settings/users');
			await expect(bob(page)).toBeVisible();
			expect(await overflow()).toBeLessThanOrEqual(0);
			await bob(page).click();
			await expect(pane(page, 'users').locator('[data-journey="tab"]')).toBeVisible();
			expect(await overflow()).toBeLessThanOrEqual(0);

			await visit(page, '/settings/dispatchers');
			await expect(worker(page)).toBeVisible();
			expect(await overflow()).toBeLessThanOrEqual(0);
			await expect(page.locator('dialog[open]')).toHaveCount(0);
		});
});

test('an admin reaches both pages from the navigation, each reading its own data only, and from the search; a new key does not come back', async ({ page }) => {
	await page.setViewportSize({ width: 1280, height: 900 });
	const calls = await stubServer(page, 'admin');
	await page.goto('/settings/appearance');
	await expect(nav(page, 'users')).toBeVisible();
	expect(calls).not.toContain('GET /dispatchers');
	await nav(page, 'users').click();
	await expect(page).toHaveURL(/\/settings\/users$/);
	await expect(bob(page)).toBeVisible();
	expect(calls).not.toContain('GET /dispatchers');
	await nav(page, 'dispatchers').click();
	await expect(page).toHaveURL(/\/settings\/dispatchers$/);
	await expect(worker(page)).toBeVisible();
	await expect(bob(page)).toHaveCount(0);

	await test.step('a new key stays up until it is closed, and does not come back after leaving the page', async () => {
		await nav(page, 'appearance').click();
		await expect(page).toHaveURL(/\/settings\/appearance$/);
		await nav(page, 'users').click();
		await pane(page, 'users').getByRole('button', { name: 'New user' }).click();
		await page.locator('dialog[open] input').fill('carol');
		await page.locator('dialog[open]').getByRole('button', { name: 'Create user' }).click();
		const secret = page.locator('dialog[open]').getByText(NEW_KEY);
		await expect(secret).toBeVisible();
		await expect(nav(page, 'dispatchers').click({ timeout: 1_000 })).rejects.toThrow();
		await expect(secret).toBeVisible();

		await page.goBack();
		await expect(page).toHaveURL(/\/settings\/appearance$/);
		await expect(page.getByText(NEW_KEY)).toHaveCount(0);
		await page.goForward();
		await expect(bob(page)).toBeVisible();
		await expect(page.getByText(NEW_KEY)).toHaveCount(0);
	});
	await test.step('the settings search finds both pages', async () => {
		await nav(page, 'appearance').click();
		await expect(page).toHaveURL(/\/settings\/appearance$/);
		const search = page.locator('nav.toc input[type="search"]');
		await search.fill('dispatch policy');
		await expect(page).toHaveURL(/\/settings\/users$/);
		await search.fill('dispatchers');
		await expect(page).toHaveURL(/\/settings\/dispatchers$/);
	});
});

// Which anchor goes where is settings.logic.test.ts; here, each page that forwards.
test('the old links land on the pages of their own', async ({ page }) => {
	await stubServer(page, 'admin');
	for (const [from, to] of [
		['/settings/instance#instance-users', 'users'],
		['/settings#instance-users', 'users'],
		['/settings#dispatchers', 'dispatchers'],
		['/access', 'users'],
		['/dispatchers', 'dispatchers']
	]) {
		await test.step(`${from} lands on /settings/${to}`, async () => {
			await page.goto(from);
			await expect(page).toHaveURL(new RegExp(`/settings/${to}$`));
			await expect(to === 'users' ? bob(page) : worker(page)).toBeVisible();
		});
	}
});

test('a non-admin opening an admin page gets no nav entry, no panel and no request', async ({ page }) => {
	await page.setViewportSize({ width: 1280, height: 900 });
	const calls = await stubServer(page, 'user');
	for (const url of [
		'/settings/users',
		'/settings/dispatchers',
		'/settings/instance#instance-users-list',
		'/settings/instance#instance-dispatchers'
	]) {
		await test.step(url, async () => {
			await page.goto(url);
			await expect(page).toHaveURL(/\/settings\/accounts#profile$/);
			await expect(nav(page, 'accounts')).toBeVisible();
			await page.waitForLoadState('networkidle');
			for (const slug of ['instance', 'users', 'dispatchers']) {
				await expect(nav(page, slug)).toHaveCount(0);
				await expect(pane(page, slug)).toHaveCount(0);
			}
			expect(calls).toEqual([]);
		});
	}
});
