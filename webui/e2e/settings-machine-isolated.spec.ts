import { expect, test, type Page } from '@playwright/test';
import { ALL_FEATURES } from '../src/lib/features.fixture';
import { session, stubApi } from './tiles.fixture';
import { waitForDrawerOpen } from './drawer.fixture';

const BOB = { ...session(0), name: 'bob work', bucket: 'working', machine_id: 'm-bob', machine_name: 'workbench' };
const MINE = { ...session(1), name: 'my work', bucket: 'working', machine_id: 'm-me', machine_name: 'desk' };
const SESSIONS = [BOB, MINE];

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
const machineRow = (id: string, user_id: string, name: string) => ({
	id,
	user_id,
	name,
	display_name: null,
	first_seen_at: now,
	last_seen_at: now,
	revoked_at: null,
	kind: 'personal',
	hue: null,
	key_preview: null,
	liveness: 'online'
});
const MACHINES: Record<string, unknown[]> = {
	'u-me': [machineRow('m-me', 'u-me', 'desk')],
	'u-bob': [machineRow('m-bob', 'u-bob', 'workbench')]
};

interface Stub {
	hidden: Set<string>;
	writes: string[];
}

async function stubServer(page: Page, role: 'admin' | 'user'): Promise<Stub> {
	await stubApi(page, SESSIONS);
	const stub: Stub = { hidden: new Set(), writes: [] };
	await page.route('**/api/v1/admin/machines/*', async (route) => {
		stub.writes.push(route.request().postData() ?? '');
		await route.fulfill({ status: 204, body: '' });
	});
	const visible = (s: (typeof SESSIONS)[number]) =>
		!stub.hidden.has(`machine:${s.machine_id}`) && !(s.machine_id === 'm-bob' && stub.hidden.has('user:u-bob'));
	await page.route(
		(url) =>
			url.pathname === '/api/v1/me' ||
			url.pathname === '/api/v1/capabilities' ||
			url.pathname === '/api/v1/sessions' ||
			url.pathname === '/api/v1/admin/storage' ||
			url.pathname === '/api/v1/admin/instance/upstream-hosts' ||
			url.pathname === '/api/v1/admin/instance/event-retention' ||
			url.pathname.startsWith('/api/v1/me/hidden-owners') ||
			url.pathname.startsWith('/api/v1/admin/users'),
		async (route) => {
			const req = route.request();
			const path = new URL(req.url()).pathname.replace('/api/v1', '');
			if (path === '/me')
				return route.fulfill({
					json: {
						role,
						user_id: role === 'admin' ? 'u-me' : 'u-bob',
						user_name: role === 'admin' ? 'admin' : 'bob',
						machine_id: null,
						scopes: [],
						token_preview: 'cctui_u_test'
					}
				});
			if (path === '/capabilities')
				return route.fulfill({
					json: {
						langfuse: { available: false, host: null, public_host: null, project_id: null },
						distribution: 'full',
						workspace: true,
						experimental: false,
						features: ALL_FEATURES.filter((f) => !OFF.includes(f)),
						switchable: ALL_FEATURES
					}
				});
			if (path === '/admin/storage') return route.fulfill({ status: 403, json: { error: 'admin token required' } });
			if (path === '/admin/instance/upstream-hosts')
				return route.fulfill({ json: { hosts: [], source: 'default', env: [], managed: [] } });
			if (path === '/admin/instance/event-retention')
				return route.fulfill({ json: { days: 90, default_days: 90, source: 'default' } });
			if (path === '/admin/users')
				return route.fulfill({ json: [userRow('u-me', 'admin'), userRow('u-bob', 'bob')] });
			const machines = path.match(/^\/admin\/users\/([^/]+)\/machines$/);
			if (machines) return route.fulfill({ json: MACHINES[machines[1]] ?? [] });
			if (path.endsWith('/acls')) return route.fulfill({ json: { user_id: 'u-me', scopes: ['read'] } });
			if (path.endsWith('/passkeys')) return route.fulfill({ json: { passkeys: [] } });
			if (path.startsWith('/admin/users')) return route.fulfill({ json: [] });
			if (path === '/me/hidden-owners')
				return route.fulfill({
					json: {
						owners: [...stub.hidden].map((key) => {
							const [kind, target_id] = key.split(':');
							return { kind, target_id, label: null };
						})
					}
				});
			const owner = path.match(/^\/me\/hidden-owners\/(user|machine)\/([^/]+)$/);
			if (owner) {
				const key = `${owner[1]}:${owner[2]}`;
				stub.writes.push(`${req.method()} ${key}`);
				if (req.method() === 'PUT') stub.hidden.add(key);
				if (req.method() === 'DELETE') stub.hidden.delete(key);
				return route.fulfill({ status: 204, body: '' });
			}
			return route.fulfill({
				json: { sessions: SESSIONS.filter(visible), parents: [], next_cursor: null, partial: false }
			});
		}
	);
	return stub;
}


for (const [name, width, height] of [['phone', 390, 844], ['desktop', 1280, 900]] as const)
	test(`${name}: a machine is kept to itself with one switch in its dialog`, async ({ page }) => {
		await page.setViewportSize({ width, height });
		const stub = await stubServer(page, 'admin');
		await page.goto('/settings/users');
		await page.locator('[data-journey="user"][data-journey-key="admin"]').click();
		await page.getByRole('tab', { name: /Machines/ }).click();
		await page.getByRole('button', { name: 'Edit machine' }).first().click();
		const keep = page.locator('dialog[open] [role="switch"]');
		if (process.env.SHOTS) {
			await page.waitForTimeout(500);
			await page.screenshot({ path: `${process.env.SHOTS}/${process.env.WHICH}-${name}.png` });
		}
		if (process.env.WHICH === 'before') return;
		await expect(keep).toHaveAttribute('aria-checked', 'false');
		await keep.click();
		await page.getByRole('button', { name: 'Save' }).click();
		await expect.poll(() => stub.writes.map((w) => JSON.parse(w).isolated)).toEqual([true]);
	});
