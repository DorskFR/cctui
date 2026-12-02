import { expect, test, type Page } from '@playwright/test';
import { ALL_FEATURES } from '../src/lib/features.fixture';
import { session, stubApi } from './tiles.fixture';

const OFF = ['self_update', 'child_sessions', 'voice', 'plugins', 'uploads', 'profiles', 'machine_spawn'];

const account = (id: string, name: string, user_id: string, user_name: string, pool_eligible: boolean) => ({
	id,
	name,
	emoji: null,
	user_id,
	user_name,
	created_at: '2026-01-01T00:00:00Z',
	updated_at: '2026-01-01T00:00:00Z',
	providers: [],
	pool_eligible,
	pool_weight: 1,
	env_names: []
});

const ACCOUNTS = [
	account('a-mine', 'alpha', 'u-me', 'me', true),
	account('a-off', 'bravo', 'u-me', 'me', false),
	account('a-theirs', 'charlie', 'u-bob', 'bob', true)
];

async function stub(page: Page) {
	await stubApi(page, [session(0)]);
	const state = ACCOUNTS.map((a) => ({ ...a }));
	const patches: { id: string; body: unknown }[] = [];
	await page.route(
		(url) => url.pathname === '/api/v1/me' || url.pathname === '/api/v1/capabilities',
		(route) => {
			if (route.request().url().endsWith('/me'))
				return route.fulfill({
					json: { role: 'user', user_id: 'u-me', user_name: 'me', machine_id: null, scopes: [], token_preview: 'cctui_u_test' }
				});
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
		}
	);
	await page.route('**/api/v1/account/**', (route) => {
		const path = new URL(route.request().url()).pathname;
		if (path === '/api/v1/account/a-mine/shares')
			return route.fulfill({ json: [{ user_id: 'u-n8n', user_name: 'n8n', granted_at: '2026-01-01T00:00:00Z' }] });
		return route.fulfill({ json: [] });
	});
	await page.route('**/api/v1/accounts**', async (route) => {
		const req = route.request();
		const path = new URL(req.url()).pathname.replace('/api/v1', '');
		if (path === '/accounts') return route.fulfill({ json: state });
		if (path === '/accounts/usage/closes') return route.fulfill({ json: { closes: [], summary: [] } });
		const one = /^\/accounts\/([^/]+)$/.exec(path);
		if (one && req.method() === 'PATCH') {
			const body = req.postDataJSON() as { pool_eligible?: boolean };
			patches.push({ id: one[1], body });
			const row = state.find((a) => a.id === one[1])!;
			if (body.pool_eligible !== undefined) row.pool_eligible = body.pool_eligible;
			return route.fulfill({ json: row });
		}
		return route.fulfill({ json: [] });
	});
	return patches;
}

const card = (page: Page, id: string) => page.locator(`article.acct#${id}`);

test('Settings › Accounts shows each account once, sharing and pool state on its card', async ({ page }) => {
	const patches = await stub(page);
	await page.goto('/settings/accounts');
	await expect(card(page, 'a-mine')).toBeVisible();

	for (const a of ACCOUNTS) {
		await expect(page.locator(`article.acct#${a.id}`)).toHaveCount(1);
		await expect(page.getByText(a.name, { exact: true }).filter({ visible: true })).toHaveCount(1);
	}
	for (const gone of ['Shared by me', 'Shared with me', 'Pool eligibility'])
		await expect(page.getByText(gone, { exact: true }).filter({ visible: true })).toHaveCount(0);

	await expect(card(page, 'a-theirs').locator('footer')).toContainText(/Shared by\s+bob/);
	await expect(card(page, 'a-mine').locator('footer')).toContainText(/Shared with\s+n8n/);
	await expect(card(page, 'a-off').getByTestId('acct-pool-excluded')).toHaveText('Excluded from pools');
	await expect(card(page, 'a-mine').getByTestId('acct-pool-excluded')).toHaveCount(0);

	await card(page, 'a-mine').locator('[data-journey="account-menu"] button').first().click();
	await page.getByRole('menuitem', { name: 'Exclude from pools' }).click();
	await expect.poll(() => patches).toEqual([{ id: 'a-mine', body: { pool_eligible: false } }]);
	await expect(card(page, 'a-mine').getByTestId('acct-pool-excluded')).toBeVisible();
});
