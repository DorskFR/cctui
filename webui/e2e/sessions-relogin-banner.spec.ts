import { expect, test, type Page } from '@playwright/test';
import { waitForDrawerOpen } from './drawer.fixture';
import { session, stubApi } from './tiles.fixture';

const NAME = 'codex session on a refused account';
const refused = { ...session(0), name: NAME, adapter_id: 'codex', model: 'gpt-6.2-sol' };
const ACCOUNT = 'acct-shared-codex';
const CREDENTIAL = 'cred-shared-codex';

const account = (ownerId: string) => ({
	id: ACCOUNT,
	name: 'team-codex',
	emoji: null,
	user_id: ownerId,
	user_name: 'ops',
	created_at: '2026-12-01T00:00:00Z',
	updated_at: '2026-12-15T03:42:00Z',
	pool_eligible: true,
	pool_weight: 1,
	env_names: [],
	providers: [
		{
			id: CREDENTIAL,
			account_id: ACCOUNT,
			provider: 'openai',
			family: 'openai',
			models: null,
			model_aliases: null,
			managed: false,
			needs_reauth: true,
			last_auth_error: "upstream provider rejected the account's refreshed credentials",
			last_auth_error_at: '2026-12-15T03:42:00Z'
		}
	]
});

async function open(page: Page, ownerId: string) {
	await stubApi(page, [refused, session(1)]);
	// Registered after stubApi, so these win over its catch-all.
	await page.route('**/api/v1/me', (route) =>
		route.fulfill({ json: { id: 'u1', name: 'dorsk', user_id: 'u1', user_name: 'dorsk', role: 'user', scopes: [] } })
	);
	await page.route(`**/api/v1/sessions/${refused.id}/bindings`, (route) =>
		route.fulfill({
			json: [{ family: 'openai', credential_id: CREDENTIAL, account_id: ACCOUNT, account_name: 'team-codex', options: [] }]
		})
	);
	await page.route('**/api/v1/accounts', (route) => route.fulfill({ json: [account(ownerId)] }));
	await page.setViewportSize({ width: 1280, height: 900 });
	await page.goto('/sessions');
	await page.locator('[data-journey="session"]', { hasText: NAME }).locator('[data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
}

test('the owner of a refused account gets a re-login button on the session', async ({ page }) => {
	await open(page, 'u1');
	const banner = page.getByTestId('relogin-banner');
	await expect(banner).toBeVisible();
	await expect(banner).toContainText('team-codex');
	await expect(banner).toContainText('OpenAI');
	await expect(banner).toContainText('refreshed credentials');
	await expect(page.getByTestId('relogin-open-account')).toHaveAttribute('href', `/accounts/${ACCOUNT}`);
});

test('a grantee of a refused shared account is told whom to ask', async ({ page }) => {
	await open(page, 'someone-else');
	const banner = page.getByTestId('relogin-banner');
	await expect(banner).toBeVisible();
	await expect(banner).toContainText('ask ops');
	await expect(page.getByTestId('relogin-open-account')).toHaveCount(0);
});
