import { expect, test, type Page } from '@playwright/test';
import { ALL_FEATURES } from '../src/lib/features.fixture';
import { session, stubApi } from './tiles.fixture';

const SHOTS = process.env.ACCOUNT_PAGE_SHOTS;
const ACCT = 'acct-1';
const resets = (h: number) => new Date(Date.now() + h * 3_600_000).toISOString();

const provider = (id: string, kind: string) => ({
	id,
	account_id: ACCT,
	provider: kind,
	family: kind,
	models: null,
	model_aliases: { fast: 'model-a' },
	managed: false,
	base_url: null,
	auth_scheme: 'oauth',
	provider_account_id: null,
	expires_at: null,
	created_at: '2026-01-01T00:00:00Z',
	last_used_at: null,
	request_count: 0,
	bytes_transferred: 0,
	total_tokens: 0,
	est_cost_usd: 0,
	soft_limits: null,
	usage_notices: null,
	header_pin: false,
	needs_reauth: false,
	last_auth_error: null,
	last_auth_error_at: null,
	settings_json: null,
	provider_settings: null,
	rate_limits: null,
	usage_probe: null
});

const PROVIDERS = [provider('p-claude', 'anthropic'), provider('p-codex', 'openai')];

const ACCOUNT = {
	id: ACCT,
	name: 'alpha',
	emoji: null,
	user_id: 'u1',
	user_name: 'dorsk',
	created_at: '2026-01-01T00:00:00Z',
	updated_at: '2026-01-01T00:00:00Z',
	providers: PROVIDERS,
	pool_eligible: true,
	pool_weight: 1,
	env_names: ['FOO', 'BAR']
};

const pct = (key: string, label: string, utilization: number, h: number) => ({
	key,
	kind: 'percent',
	label,
	utilization,
	resets_at: resets(h)
});

const usageFor = (p: (typeof PROVIDERS)[number]) => ({
	account_id: p.id,
	provider: p.provider,
	usage: null,
	windows: [pct('session', '5h', 25, 1), pct('weekly_all', '7d', 58, 17)],
	age_secs: 0,
	limit_reset: null,
	limit_resets: []
});

async function stub(page: Page) {
	await stubApi(page, [session(0)]);
	await page.route(
		(url) => url.pathname === '/api/v1/me' || url.pathname === '/api/v1/capabilities',
		(route) => {
			if (route.request().url().endsWith('/me'))
				return route.fulfill({
					json: { role: 'user', user_id: 'u1', user_name: 'dorsk', machine_id: null, scopes: [], token_preview: 'cctui_u_test' }
				});
			return route.fulfill({
				json: {
					langfuse: { available: false, host: null, public_host: null, project_id: null },
					distribution: 'full',
					workspace: true,
					experimental: false,
					features: ALL_FEATURES,
					switchable: ALL_FEATURES
				}
			});
		}
	);
	await page.route('**/api/v1/accounts**', (route) => {
		const path = new URL(route.request().url()).pathname.replace('/api/v1', '');
		if (path === '/accounts') return route.fulfill({ json: [ACCOUNT] });
		if (path === '/accounts/usage')
			return route.fulfill({
				json: PROVIDERS.map((p) => ({
					...usageFor(p),
					account: ACCT,
					account_name: 'alpha',
					account_emoji: null,
					header_pin: false
				}))
			});
		if (path === '/accounts/usage/closes') return route.fulfill({ json: { closes: [], summary: [] } });
		if (path === '/accounts/settings-catalog') return route.fulfill({ json: { keys: [], env: [], blocked: [] } });
		if (path === `/accounts/${ACCT}/tool-policy`)
			return route.fulfill({
				json: { terms: ['secret'], patterns: [], protected_owners: [], exempt_roots: [], hooks: [] }
			});
		if (path === `/accounts/${ACCT}/service-tokens`) return route.fulfill({ json: [] });
		const history = /^\/accounts\/([^/]+)\/usage\/history$/.exec(path);
		if (history) return route.fulfill({ json: { account_id: history[1], samples: [] } });
		const one = /^\/accounts\/([^/]+)\/usage$/.exec(path);
		if (one) {
			const p = PROVIDERS.find((x) => x.id === one[1]);
			if (p) return route.fulfill({ json: usageFor(p) });
		}
		return route.fallback();
	});
}

const crumbs = (page: Page) => page.getByRole('navigation', { name: 'breadcrumb' });

test.describe('account page', () => {
	test('the gear opens the provider page and the breadcrumb walks back up', async ({ page }) => {
		await page.setViewportSize({ width: 1400, height: 1000 });
		await stub(page);
		await page.goto('/accounts', { waitUntil: 'domcontentloaded' });
		const card = page.locator('main article.acct').first();
		await expect(card).toBeVisible({ timeout: 30_000 });

		await card.getByRole('button', { name: 'Edit provider' }).first().click();
		await expect(page).toHaveURL(`/accounts/${ACCT}/providers/p-claude`);
		await expect(crumbs(page)).toContainText(/Accounts.*alpha.*Claude/);
		await expect(page.locator('#provider-settings')).toBeVisible();
		await expect(page.getByRole('tab')).toHaveCount(0);
		await expect(page.locator('main')).not.toContainText('Codex');
		await expect(page.locator('[data-journey="account-summary-env"]')).toHaveCount(0);

		await crumbs(page).getByRole('link', { name: 'alpha' }).click();
		await expect(page).toHaveURL(`/accounts/${ACCT}`);
		await expect(page.locator('[data-journey="account-provider-row"]')).toHaveCount(2);

		await page.goBack();
		await expect(page).toHaveURL(`/accounts/${ACCT}/providers/p-claude`);
		await page.goForward();
		await expect(page).toHaveURL(`/accounts/${ACCT}`);

		await page.getByRole('link', { name: 'Open Codex' }).click();
		await expect(page).toHaveURL(`/accounts/${ACCT}/providers/p-codex`);
		await expect(crumbs(page)).toContainText(/alpha.*Codex/);

		await crumbs(page).getByRole('link', { name: 'Accounts' }).click();
		await expect(page).toHaveURL('/accounts');
	});

	test('deep links land on the tab and picking a tab updates the URL', async ({ page }) => {
		await page.setViewportSize({ width: 1400, height: 1000 });
		await stub(page);
		await page.goto(`/accounts/${ACCT}/providers/p-claude/aliases`, { waitUntil: 'domcontentloaded' });
		const settings = page.locator('#provider-settings');
		await expect(settings).toBeVisible({ timeout: 30_000 });
		await expect(settings.locator('[aria-current="page"], .active').first()).toContainText('Aliases');

		await settings.getByRole('button', { name: 'Limits', exact: true }).click();
		await expect(page).toHaveURL(`/accounts/${ACCT}/providers/p-claude/limits`);
	});

	test('the old provider query forwards to the provider page', async ({ page }) => {
		await stub(page);
		await page.goto(`/accounts/${ACCT}?provider=p-codex&page=resets`, { waitUntil: 'domcontentloaded' });
		await expect(page).toHaveURL(`/accounts/${ACCT}/providers/p-codex/resets`, { timeout: 30_000 });
		await expect(crumbs(page)).toContainText(/alpha.*Codex/);
	});

	test('the account page summarises the account in at most two phone screens', async ({ page }) => {
		await page.setViewportSize({ width: 390, height: 844 });
		await stub(page);
		await page.goto(`/accounts/${ACCT}`, { waitUntil: 'domcontentloaded' });
		await expect(page.locator('[data-journey="account-provider-row"]')).toHaveCount(2, { timeout: 30_000 });
		await expect(page.locator('[data-journey="account-summary-env"]')).toContainText('2 variable');
		await expect(page.locator('[data-journey="account-summary-guard"]')).toContainText('On, 1 rule');
		await expect(page.locator('[data-journey="account-summary-tokens"]')).toBeVisible();
		await expect(page.getByRole('button', { name: 'Delete account' })).toBeVisible();
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/account-390.png`, fullPage: true });

		const m = await page.evaluate(() => {
			const doc = document.scrollingElement ?? document.documentElement;
			const main = document.querySelector('main.content') as HTMLElement;
			return { h: Math.max(main.scrollHeight, doc.scrollHeight), w: doc.scrollWidth, winH: window.innerHeight };
		});
		console.log('account page at 390px', JSON.stringify(m));
		expect(m.h).toBeLessThanOrEqual(2 * m.winH);
		expect(m.w).toBeLessThanOrEqual(390);

		const envEdit = page.locator('[data-journey="account-summary-env"]').getByRole('button');
		await envEdit.click();
		await expect(envEdit).toHaveAttribute('aria-expanded', 'true');
		await page.getByRole('link', { name: 'Open Claude' }).click();
		await expect(page).toHaveURL(`/accounts/${ACCT}/providers/p-claude`);
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/provider-390.png`, fullPage: true });
	});
});
