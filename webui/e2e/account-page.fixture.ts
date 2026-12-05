import type { Page } from '@playwright/test';
import { ALL_FEATURES } from '../src/lib/features.fixture';
import { session, stubApi } from './tiles.fixture';

export const ACCT = 'acct-1';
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

export interface AccountStub {
	policyPuts: unknown[];
}

export async function stub(page: Page, { userId = 'u1' }: { userId?: string } = {}): Promise<AccountStub> {
	const seen: AccountStub = { policyPuts: [] };
	await stubApi(page, [session(0)]);
	await page.route(
		(url) => url.pathname === '/api/v1/me' || url.pathname === '/api/v1/capabilities',
		(route) => {
			if (route.request().url().endsWith('/me'))
				return route.fulfill({
					json: { role: 'user', user_id: userId, user_name: userId === 'u1' ? 'dorsk' : 'guest', machine_id: null, scopes: [], token_preview: 'cctui_u_test' }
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
		if (path === `/accounts/${ACCT}/tool-policy` && route.request().method() === 'PUT') {
			const body = route.request().postDataJSON();
			seen.policyPuts.push(body);
			return route.fulfill({ json: body });
		}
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
	return seen;
}

export const crumbs = (page: Page) => page.getByRole('navigation', { name: 'breadcrumb' });
