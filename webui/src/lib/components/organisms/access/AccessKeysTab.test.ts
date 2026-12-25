// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { ApiKeyRow } from '@bindings/ApiKeyRow';
import { m } from '#lib/paraglide/messages.js';

type Outcome = { id: string; revoked: boolean; error: string | null };

const state = vi.hoisted(() => ({
	rows: [] as unknown[],
	preview: '',
	revokeKeys: null as unknown as (userId: string, ids: string[]) => Promise<{ outcomes: Outcome[] }>
}));

vi.mock('#lib/queries/index.ts', () => ({
	useUserKeys: () => ({ data: state.rows, isLoading: false }),
	useMe: () => ({ data: { token_preview: state.preview } }),
	useUserActions: () => ({ revokeKeys: state.revokeKeys, revokeKey: vi.fn(async () => {}) })
}));
const toasts = vi.hoisted(() => ({ ok: vi.fn(), error: vi.fn() }));
vi.mock('#lib/toast.svelte.ts', () => ({ toasts }));

const { default: AccessKeysTab } = await import('./AccessKeysTab.svelte');

const LONG = 'review bot for the nightly integration pipeline, second runner';

const row = (id: string, label: string, over: Partial<ApiKeyRow> = {}): ApiKeyRow => ({
	id,
	label,
	key_preview: `cctui_u_${id}…0000`,
	kind: 'user',
	created_at: '2026-01-01T00:00:00Z',
	expires_at: null,
	revoked_at: null,
	last_used_at: null,
	scopes: ['read'],
	...over
});

const button = (label: string, scope = 'body') =>
	[...document.querySelectorAll<HTMLButtonElement>(`${scope} button`)].find(
		(b) => b.textContent?.trim() === label
	);
const bodyRows = () => [...document.querySelectorAll('tbody tr[data-part="row"]')];
const rowBoxes = () =>
	[...document.querySelectorAll<HTMLInputElement>('tbody [data-part="pick"] input[type="checkbox"]')];
const selectAll = () =>
	document.querySelector<HTMLInputElement>('[data-part="selection-bar"] input[type="checkbox"]');

let comp: ReturnType<typeof mount> | null = null;
const render = (canManage = true, canRevoke = canManage) => {
	comp = mount(AccessKeysTab, {
		target: document.body,
		props: {
			userId: 'u1',
			ceiling: new Set(['read']),
			mintable: new Set(['read']),
			canMint: false,
			canManage,
			canRevoke,
			onsecret: () => {}
		}
	});
	flushSync();
};

beforeEach(() => {
	globalThis.ResizeObserver ??= class {
		observe() {}
		unobserve() {}
		disconnect() {}
	} as unknown as typeof ResizeObserver;
	state.rows = [];
	state.preview = '';
	state.revokeKeys = vi.fn(async (_u: string, ids: string[]) => ({
		outcomes: ids.map((id) => ({ id, revoked: true, error: null }))
	}));
	toasts.ok.mockClear();
	toasts.error.mockClear();
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

describe('AccessKeysTab', () => {
	it('renders a long key label in full, as text and as a focusable title', () => {
		state.rows = [row('k1', LONG), row('m1', 'build-host', { kind: 'machine' })];
		render();
		const label = document.querySelector<HTMLElement>('[data-part="key-label"]');
		expect(label?.textContent).toBe(LONG);
		expect(label?.getAttribute('title')).toBe(LONG);
		expect(label?.getAttribute('tabindex')).toBe('0');
		expect(document.querySelector('.badge')?.getAttribute('title')).toBe('build-host');
	});

	it('puts each checkbox in flow before the key icon, and the selection bar in flow above the table', () => {
		state.rows = [row('k1', LONG), row('m1', 'build-host', { kind: 'machine' })];
		render();
		button(m.l4_select_keys())?.click();
		flushSync();

		expect(document.querySelector('table')?.classList.contains('fixed')).toBe(true);
		for (const tr of bodyRows()) {
			const lead = tr.querySelector('.lead');
			const parts = [...(lead?.children ?? [])].map((el) => el.className.split(' ')[0]);
			expect(parts.slice(0, 2)).toEqual(['pick', 'glyph']);
		}
		const bar = document.querySelector('[data-part="selection-bar"]');
		expect(bar?.hasAttribute('popover')).toBe(false);
		expect(bar?.parentElement?.tagName).toBe('SECTION');
		expect(document.querySelector('[data-tsu="DataTable"]')?.compareDocumentPosition(bar as Node)).toBe(
			Node.DOCUMENT_POSITION_PRECEDING
		);
		expect(button(m.l4_select_keys())).toBeUndefined();
	});

	it('toggles a row on row click while selecting and leaves selection on Done', () => {
		state.rows = [row('k1', 'alpha'), row('k2', 'beta')];
		render();
		button(m.l4_select_keys())?.click();
		flushSync();
		(bodyRows()[1] as HTMLElement).click();
		flushSync();
		expect(rowBoxes().map((b) => b.checked)).toEqual([false, true]);
		expect(selectAll()?.indeterminate).toBe(true);

		button(m.l4_done(), '[data-part="selection-bar"]')?.click();
		flushSync();
		expect(rowBoxes()).toHaveLength(0);
		expect(document.querySelector('[data-part="selection-bar"]')).toBeNull();
	});

	it('offers no selection to a viewer who cannot manage keys', () => {
		state.rows = [row('k1', 'alpha')];
		render(false);
		expect(button(m.l4_select_keys())).toBeUndefined();
	});

	it('lets a person who edits no scopes still revoke their keys', () => {
		state.rows = [row('k1', 'alpha')];
		render(false, true);
		expect(button(m.l4_select_keys())).toBeDefined();
		const labelled = (label: string) => document.querySelector(`button[aria-label="${label}"]`);
		expect(labelled(m.users_revoke_key())).not.toBeNull();
		expect(labelled(m.access_edit_scopes())).toBeNull();
	});

	it('selects only active keys and revokes them in one call after one confirm with warnings', async () => {
		state.rows = [
			row('k1', 'alpha'),
			row('m1', 'build-host', { kind: 'machine' }),
			row('k3', 'old', { revoked_at: '2026-02-01T00:00:00Z' })
		];
		state.preview = 'cctui_u_k1…0000';
		render();

		button(m.l4_select_keys())?.click();
		flushSync();
		expect(bodyRows()).toHaveLength(2);
		expect(rowBoxes()).toHaveLength(2);

		selectAll()?.click();
		flushSync();
		expect(rowBoxes().every((b) => b.checked)).toBe(true);

		button(m.l4_revoke_selected({ count: 2 }), '[data-part="selection-bar"]')?.click();
		await vi.waitFor(() =>
			expect(document.querySelector('[data-part="bulk-confirm"]')).not.toBeNull()
		);
		const confirm = document.querySelector('[data-part="bulk-confirm"]');
		expect([...(confirm?.querySelectorAll('li') ?? [])].map((li) => li.textContent)).toEqual([
			'alpha',
			'build-host'
		]);
		expect(confirm?.querySelector('[data-warn="current"]')?.textContent).toBe(
			m.l4_warn_current({ key: 'alpha' })
		);
		expect(confirm?.querySelector('[data-warn="machine"]')?.textContent).toBe(
			m.l4_warn_machine({ key: 'build-host' })
		);
		expect(state.revokeKeys).not.toHaveBeenCalled();

		button(m.users_revoke(), 'dialog[open]')?.click();
		await vi.waitFor(() => expect(state.revokeKeys).toHaveBeenCalledTimes(1));
		expect(state.revokeKeys).toHaveBeenCalledWith('u1', ['k1', 'm1']);
		await vi.waitFor(() => expect(toasts.ok).toHaveBeenCalledWith(m.l4_keys_revoked({ count: 2 })));
		expect(toasts.error).not.toHaveBeenCalled();
	});

	it('reports a partial failure per key and keeps the refused keys selected', async () => {
		state.rows = [row('k1', 'alpha'), row('k2', 'beta')];
		state.revokeKeys = vi.fn(async () => ({
			outcomes: [
				{ id: 'k1', revoked: true, error: null },
				{ id: 'k2', revoked: false, error: 'refused' }
			]
		}));
		render();

		button(m.l4_select_keys())?.click();
		flushSync();
		selectAll()?.click();
		flushSync();
		button(m.l4_revoke_selected({ count: 2 }), '[data-part="selection-bar"]')?.click();
		await vi.waitFor(() => expect(button(m.users_revoke(), 'dialog[open]')).toBeDefined());
		button(m.users_revoke(), 'dialog[open]')?.click();

		await vi.waitFor(() =>
			expect(toasts.error).toHaveBeenCalledWith(
				m.l4_keys_not_revoked({ failed: 1, total: 2, details: 'beta: refused' })
			)
		);
		expect(toasts.ok).toHaveBeenCalledWith(m.l4_keys_revoked({ count: 1 }));
		flushSync();
		expect(rowBoxes().map((b) => b.checked)).toEqual([false, true]);
	});
});
