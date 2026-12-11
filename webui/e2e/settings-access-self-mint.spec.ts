import { expect, test, type Page } from '@playwright/test';
import { ALL_FEATURES } from '../src/lib/features.fixture';
import { session, stubApi } from './tiles.fixture';

const ME = 'u-plain';
const CEILING = ['read', 'spawn', 'dispatch'];
const SIGN_IN = 'cctui_u_signin';
const ADMIN_ONLY = [
	/^GET \/users$/,
	/^PATCH \/users\/[^/]+\/acls$/,
	/^DELETE \/users\/[^/]+\/keys\/[^/]+$/,
	/^PATCH \/users\/[^/]+\/keys\/[^/]+\/acls$/,
	/^(GET|POST) \/users\/[^/]+\/tokens$/,
	/^GET \/users\/[^/]+\/(machines|passkeys|dispatch-policy)$/,
	/^(GET|POST|PATCH|PUT|DELETE) \/admin\//
];
const JOURNEY_PROBE = `GET /admin/users/${ME}/machines`;

type Key = { id: string; label: string | null; scopes: string[]; secret: string };

async function stubServer(page: Page) {
	const keys: Key[] = [{ id: 'k-signin', label: 'sign-in', scopes: [...CEILING], secret: SIGN_IN }];
	const refused: string[] = [];
	const minted: { requested: string[]; granted: string[] }[] = [];
	await stubApi(page, [session(0)]);
	await page.route('**/api/v1/**', async (route) => {
		const req = route.request();
		const path = new URL(req.url()).pathname.replace('/api/v1', '');
		const call = `${req.method()} ${path}`;
		if (path === '/capabilities') {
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
		if (path === '/me') {
			const bearer = req.headers()['authorization']?.replace('Bearer ', '') ?? SIGN_IN;
			const key = keys.find((k) => k.secret === bearer);
			if (!key) return route.fulfill({ status: 401, json: { error: 'unknown key' } });
			return route.fulfill({
				json: { role: 'user', user_id: ME, user_name: 'plain', machine_id: null, scopes: key.scopes, token_preview: 'cctui_u_…' }
			});
		}
		if (ADMIN_ONLY.some((re) => re.test(call)) || (path.startsWith('/users/') && !path.startsWith(`/users/${ME}/`))) {
			refused.push(call);
			return route.fulfill({ status: 403, json: { error: 'admin scope required' } });
		}
		if (call === `GET /users/${ME}/acls`) return route.fulfill({ json: { user_id: ME, scopes: CEILING } });
		if (call === `GET /users/${ME}/keys`) {
			return route.fulfill({
				json: keys.map((k) => ({
					id: k.id,
					label: k.label,
					key_preview: 'cctui_u_…',
					kind: 'user',
					created_at: '2026-01-01T00:00:00Z',
					expires_at: null,
					revoked_at: null,
					last_used_at: null,
					scopes: k.scopes
				}))
			});
		}
		if (call === `POST /users/${ME}/keys`) {
			const body = req.postDataJSON() as { label: string | null; scopes: string[] };
			const granted = body.scopes.filter((s) => CEILING.includes(s));
			const key: Key = { id: `k-${keys.length}`, label: body.label, scopes: granted, secret: `cctui_u_minted${keys.length}` };
			keys.push(key);
			minted.push({ requested: body.scopes, granted });
			return route.fulfill({ json: { id: key.id, key: key.secret, scopes: granted } });
		}
		return route.fallback();
	});
	return { keys, refused, minted };
}

test('a plain user mints their own key with dispatch, and the key holds exactly the ceiling', async ({ page }) => {
	const server = await stubServer(page);
	await page.goto('/settings/accounts#profile');

	const ceiling = page.locator('[data-journey="ceiling"]');
	await expect(ceiling).toContainText('read · spawn · dispatch');
	await expect(page.getByRole('tab', { name: /Tokens/ })).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Edit scopes' })).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Revoke key' })).toHaveCount(0);

	await page.locator('[data-journey="mint-key"]').click();
	const dialog = page.getByRole('dialog');
	await expect(dialog).toBeVisible();
	for (const scope of CEILING) await expect(dialog.getByRole('switch', { name: scope, exact: true })).toBeEnabled();
	for (const scope of ['enroll', 'admin']) await expect(dialog.getByRole('switch', { name: scope, exact: true })).toBeDisabled();
	await dialog.getByRole('switch', { name: 'spawn', exact: true }).click();
	await dialog.getByRole('switch', { name: 'dispatch', exact: true }).click();
	await dialog.getByRole('button', { name: 'New key', exact: true }).click();

	await expect.poll(() => server.minted.length).toBe(1);
	expect(server.minted[0].requested.sort()).toEqual([...CEILING].sort());
	const secret = server.keys.at(-1)!.secret;
	const me = await page.evaluate(async (token) => {
		const r = await fetch('/api/v1/me', { headers: { Authorization: `Bearer ${token}` } });
		return (await r.json()) as { scopes: string[] };
	}, secret);
	expect(me.scopes.sort()).toEqual([...CEILING].sort());
	expect(server.refused.filter((call) => call !== JOURNEY_PROBE)).toEqual([]);
});
