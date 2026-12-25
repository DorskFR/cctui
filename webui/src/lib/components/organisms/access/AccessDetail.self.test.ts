// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { ApiKeyRow } from '@bindings/ApiKeyRow';
import { m } from '#lib/paraglide/messages.js';
import { setMyScopes } from './myScopes.svelte';

const state = vi.hoisted(() => ({
	ceiling: [] as string[],
	keys: [] as unknown[],
	mintKey: null as unknown as (userId: string, label: string | null, scopes: string[]) => Promise<unknown>
}));

vi.mock('#lib/queries/index.ts', () => {
	const q = <T>(data: T) => ({ data, isLoading: false, isError: false });
	return {
		useUserAcls: () => q({ user_id: 'u1', scopes: state.ceiling }),
		useUserKeys: () => q(state.keys),
		useMe: () => q({ user_id: 'u1', user_name: 'jeanne', token_preview: 'cctui_u_zz…zz' }),
		useMachines: () => q([]),
		useSessions: () => q({ sessions: [] }),
		useTokens: () => q([]),
		useUserPasskeys: () => q({ passkeys: [] }),
		useHiddenOwners: () => q({ owners: [] }),
		useHiddenOwnerActions: () => ({}),
		useUserActions: () => ({ mintKey: state.mintKey })
	};
});
vi.mock('#lib/toast.svelte.ts', () => ({ toasts: { ok: vi.fn(), error: vi.fn() } }));

const { default: AccessDetail } = await import('./AccessDetail.svelte');

const key = (id: string, scopes: string[]): ApiKeyRow =>
	({
		id,
		label: `key-${id}`,
		key_preview: 'cctui_u_ab…cd',
		kind: 'user',
		created_at: '2026-01-01T00:00:00Z',
		expires_at: null,
		revoked_at: null,
		last_used_at: null,
		scopes
	}) as ApiKeyRow;

const buttons = (scope = 'body') => [...document.querySelectorAll<HTMLButtonElement>(`${scope} button`)];
const byLabel = (label: string, scope = 'body') =>
	buttons(scope).find((b) => b.textContent?.trim() === label || b.getAttribute('aria-label') === label);
const scopeSwitch = (s: string) =>
	document.querySelector<HTMLButtonElement>(`dialog[open] button[role="switch"][aria-label="${s}"]`);

let comp: ReturnType<typeof mount> | null = null;
const render = (isAdmin: boolean) => {
	comp = mount(AccessDetail, {
		target: document.body,
		props: {
			user: {
				id: 'u1',
				name: 'jeanne',
				created_at: '2026-01-01T00:00:00Z',
				revoked_at: null,
				disabled_at: null,
				can_dispatch: true,
				last_seen_at: null
			},
			isAdmin,
			isSelf: true,
			accounts: [],
			onsecret: vi.fn(),
			ongone: vi.fn()
		}
	});
	flushSync();
};

beforeEach(() => {
	state.ceiling = ['read', 'spawn', 'dispatch'];
	state.keys = [key('k1', ['read'])];
	state.mintKey = vi.fn(async () => ({ id: 'k2', key: 'cctui_u_secret', scopes: ['read', 'dispatch'] }));
	setMyScopes(['read', 'spawn', 'dispatch']);
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

describe('AccessDetail, a plain user on their own page', () => {
	it('shows the ceiling and only the controls the server lets a non-admin use', () => {
		render(false);
		const ceiling = document.querySelector('[data-journey="ceiling"]')?.textContent ?? '';
		expect(ceiling).toContain('read · spawn · dispatch');

		const tabs = [...document.querySelectorAll('[role="tab"]')].map((t) => t.textContent?.trim());
		expect(tabs).toHaveLength(2);
		expect(tabs[0]).toBe(m.access_tab_keys());
		expect(byLabel(m.common_actions())).toBeUndefined();

		expect(byLabel(m.users_mint_key())).toBeDefined();
		expect(byLabel(m.access_edit_scopes())).toBeUndefined();
		expect(byLabel(m.users_revoke_key())).toBeDefined();
	});

	it('flags the ceiling scopes a key lacks', () => {
		render(false);
		const lacking = [...document.querySelectorAll('[data-lacks]')].map((e) => e.getAttribute('data-scope'));
		expect(lacking).toEqual(['spawn', 'dispatch']);
		expect(document.querySelector('[data-scope="spawn"]')?.getAttribute('title')).toBe(
			m.access_scope_key_lacks({ scope: 'spawn' })
		);
	});

	it('mints within the ceiling: only ceiling scopes can be ticked', async () => {
		render(false);
		byLabel(m.users_mint_key())?.click();
		await vi.waitFor(() => expect(document.querySelector('dialog[open]')).not.toBeNull());
		expect(document.querySelector('dialog[open]')?.textContent).toContain(m.access_key_self_help());
		expect(document.querySelector('dialog[open]')?.textContent).toContain(m.access_scope_desc_spawn());
		for (const s of ['read', 'spawn', 'dispatch']) expect(scopeSwitch(s)?.disabled).toBe(false);
		for (const s of ['enroll', 'admin']) expect(scopeSwitch(s)?.disabled).toBe(true);

		scopeSwitch('dispatch')?.click();
		flushSync();
		byLabel(m.users_mint_key(), 'dialog[open]')?.click();
		await vi.waitFor(() => expect(state.mintKey).toHaveBeenCalledWith('u1', null, ['read', 'dispatch']));
	});

	it('caps the picker at what this sign-in holds', async () => {
		setMyScopes(['read']);
		render(false);
		byLabel(m.users_mint_key())?.click();
		await vi.waitFor(() => expect(document.querySelector('dialog[open]')).not.toBeNull());
		expect(scopeSwitch('read')?.disabled).toBe(false);
		expect(scopeSwitch('dispatch')?.disabled).toBe(true);
	});

	it('keeps edit and revoke for an admin', () => {
		render(true);
		expect(byLabel(m.access_edit_scopes())).toBeDefined();
		expect(byLabel(m.users_revoke_key())).toBeDefined();
	});
});
