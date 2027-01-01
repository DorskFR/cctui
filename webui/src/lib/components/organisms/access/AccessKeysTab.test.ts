// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { ApiKeyRow } from '@bindings/ApiKeyRow';
import { m } from '#lib/paraglide/messages.js';

type Outcome = { id: string; revoked: boolean; error: string | null };

const state = vi.hoisted(() => ({
	rows: [] as unknown[],
	preview: '',
	mintClientKey: null as unknown as (...args: unknown[]) => Promise<{ key: string }>,
	purge: undefined as unknown,
	setClientKeyPurge: null as unknown as (...args: unknown[]) => Promise<void>,
	confirmClientKeyPurge: null as unknown as (...args: unknown[]) => Promise<void>,
	revokeKeys: null as unknown as (userId: string, ids: string[]) => Promise<{ outcomes: Outcome[] }>
}));

vi.mock('#lib/queries/index.ts', () => ({
	useUserKeys: () => ({ data: state.rows, isLoading: false }),
	useMe: () => ({ data: { token_preview: state.preview, user_id: 'u1' } }),
	useProfiles: () => ({ data: [{ id: 'p1', name: 'kestrel' }] }),
	useMachines: () => ({
		data: [
			{ id: 'm1', name: 'desk', display_name: null, kind: 'persistent', revoked_at: null },
			{ id: 'm2', name: 'old', display_name: null, kind: 'persistent', revoked_at: '2026-01-01T00:00:00Z' },
			{ id: 'm3', name: 'pod', display_name: null, kind: 'ephemeral', revoked_at: null }
		]
	}),
	useClientKeyPurge: () => ({ data: state.purge, isError: false }),
	useUserActions: () => ({
		revokeKeys: state.revokeKeys,
		revokeKey: vi.fn(async () => {}),
		mintClientKey: state.mintClientKey,
		setClientKeyPurge: state.setClientKeyPurge,
		confirmClientKeyPurge: state.confirmClientKeyPurge
	})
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
const render = (canManage = true, canRevoke = canManage, over: object = {}) => {
	comp = mount(AccessKeysTab, {
		target: document.body,
		props: {
			userId: 'u1',
			ceiling: new Set(['read']),
			mintable: new Set(['read']),
			canMint: false,
			canManage,
			canRevoke,
			onsecret: () => {},
			...over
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

describe('a program key', () => {
	const bound = { profile_id: 'p1', profile_name: 'kestrel', machine_id: 'm1', machine_name: 'desk', working_dir: '/home/me/kestrel', usable: true, allowed_tools: [] as string[], delete_confirmed: false };

	it('says what it is bound to, has no scopes to edit, and warns once it is dead', () => {
		state.rows = [row('k1', 'Kestrel', { kind: 'client', scopes: [], client: bound })];
		render();
		const cell = document.querySelector('[data-part="client-key"]');
		expect(cell?.textContent).toContain(m.client_key_bound({ profile: 'kestrel', machine: 'desk' }));
		expect(cell?.textContent).toContain('/home/me/kestrel');
		expect(cell?.textContent).not.toContain(m.client_key_unusable());
		expect(document.querySelector(`[aria-label="${m.access_edit_scopes()}"]`)).toBeNull();
		expect(document.querySelector(`[aria-label="${m.users_revoke_key()}"]`)).toBeTruthy();
		if (comp) unmount(comp);
		state.rows = [row('k1', 'Kestrel', { kind: 'client', scopes: [] })];
		render();
		expect(document.body.textContent).toContain(m.client_key_unusable());
	});

	it('is made from a profile, a machine, a folder and an end', async () => {
		state.mintClientKey = vi.fn(async () => ({ key: 'secret' }));
		const onsecret = vi.fn();
		render(true, true, { canMint: true, onsecret });
		button(m.client_key_new())?.click();
		flushSync();
		const make = () => button(m.client_key_make());
		const fill = (el: HTMLInputElement | HTMLSelectElement, value: string) => {
			el.value = value;
			el.dispatchEvent(new Event(el instanceof HTMLSelectElement ? 'change' : 'input', { bubbles: true }));
			flushSync();
		};
		const [name, folder] = document.querySelectorAll<HTMLInputElement>('dialog input');
		const [profile, machine] = document.querySelectorAll<HTMLSelectElement>('dialog select');
		expect([...machine.options].map((o) => o.value)).toEqual(['', 'm1']);
		fill(name, 'Kestrel');
		fill(profile, 'p1');
		fill(machine, 'm1');
		fill(folder, 'kestrel');
		expect(make()?.disabled).toBe(true);
		fill(folder, '/home/me/kestrel/');
		expect(make()?.disabled).toBe(false);
		make()?.click();
		await vi.waitFor(() => expect(onsecret).toHaveBeenCalledOnce());
		const [user, label, client, ends] = vi.mocked(state.mintClientKey).mock.calls[0];
		expect([user, label]).toEqual(['u1', 'Kestrel']);
		expect(client).toEqual({ profile_id: 'p1', machine_id: 'm1', working_dir: '/home/me/kestrel' });
		expect('delete_after_hours' in (client as object), 'its sessions stay unless somebody asks').toBe(false);
		expect(Math.round(((ends as Date).getTime() - Date.now()) / 86_400_000)).toBe(90);
	});

	it('says in words which tools it uses without asking', () => {
		const client = { ...bound, allowed_tools: ['mcp__kestrel__turn', 'mcp__notes__*'] };
		state.rows = [row('k1', 'Kestrel', { kind: 'client', scopes: [], client })];
		render();
		const words = [m.client_tools_one({ tool: 'turn', server: 'kestrel' }), m.client_tools_all({ server: 'notes' })];
		expect(document.querySelector('[data-part="client-key"]')?.textContent).toContain(
			m.client_tools_says({ tools: words.join(', ') })
		);
	});

	it('takes named tools of a program, and nothing that would allow more', async () => {
		state.mintClientKey = vi.fn(async () => ({ key: 'secret' }));
		render(true, true, { canMint: true });
		button(m.client_key_new())?.click();
		flushSync();
		const set = (el: HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement, value: string) => {
			el.value = value;
			el.dispatchEvent(new Event(el instanceof HTMLSelectElement ? 'change' : 'input', { bubbles: true }));
			flushSync();
		};
		const [name, folder] = document.querySelectorAll<HTMLInputElement>('dialog input');
		const [profile, machine] = document.querySelectorAll<HTMLSelectElement>('dialog select');
		const tools = document.querySelector<HTMLTextAreaElement>('dialog textarea')!;
		set(name, 'Kestrel');
		set(profile, 'p1');
		set(machine, 'm1');
		set(folder, '/home/me/kestrel');
		for (const no of ['*', 'Bash', 'mcp__*', 'mcp__kestrel__t*', 'mcp__cctui__CctuiSend', 'mcp__kestrel__turn Bash']) {
			set(tools, no);
			expect(button(m.client_key_make())?.disabled, no).toBe(true);
			expect(document.querySelector('[data-part="tools-in-words"]'), no).toBeNull();
		}
		set(tools, 'mcp__kestrel__turn\nmcp__notes__*, mcp__kestrel__turn');
		expect(document.querySelector('[data-part="tools-in-words"]')?.textContent).toContain(
			m.client_tools_all({ server: 'notes' })
		);
		button(m.client_key_make())?.click();
		await vi.waitFor(() => expect(state.mintClientKey).toHaveBeenCalledOnce());
		expect(vi.mocked(state.mintClientKey).mock.calls[0][2]).toMatchObject({
			allowed_tools: ['mcp__kestrel__turn', 'mcp__notes__*']
		});
	});

	describe('whose sessions can be deleted', () => {
		const session = (id: string, over: object) => ({ session_id: id, name: id, state: 'due', last_activity: '2026-12-20T08:00:00Z', messages: 4, pictures: 0, ...over });
		const standing = (confirmed_at: string | null) => ({
			delete_after_hours: 24,
			changed_at: '2026-12-19T00:00:00Z',
			confirmed_at,
			due: 1,
			deleting: 0,
			silent: 1,
			kept: 2,
			sessions: [
				session('morning', { pictures: 3 }),
				session('away', { state: 'silent', asked_at: '2026-12-21T08:00:00Z' }),
				session('mine', { state: 'kept', reason: 'person_wrote' }),
				session('odd', { state: 'kept', reason: 'a word of next year' })
			]
		});
		const open = (hours: number | undefined, confirmed: boolean, canRevoke = true) => {
			state.setClientKeyPurge = vi.fn(async () => {});
			state.confirmClientKeyPurge = vi.fn(async () => {});
			const client = { ...bound, delete_after_hours: hours, delete_confirmed: confirmed };
			state.rows = [row('k1', 'Kestrel', { kind: 'client', scopes: [], client })];
			render(false, canRevoke);
			document.querySelector<HTMLElement>('[data-journey="client-key-purge"]')?.click();
			flushSync();
		};
		const dialog = () => document.querySelector('dialog')?.textContent ?? '';
		const choose = (hours: string) => {
			const select = document.querySelector<HTMLSelectElement>('dialog select')!;
			select.value = hours;
			select.dispatchEvent(new Event('change', { bubbles: true }));
			flushSync();
		};

		it('shows what would go and what stays and why, and confirms exactly those hours', async () => {
			state.purge = standing(null);
			open(24, false);
			expect(document.querySelector('[data-part="client-key"]')?.textContent).toContain(
				m.client_purge_line_waits({ after: m.client_purge_hours({ count: 24 }) })
			);
			expect(document.querySelector('[data-part="purge-goes"]')?.textContent).toBe(
				m.client_purge_goes({ count: 2, pictures: 3 })
			);
			expect(dialog()).toContain(m.client_purge_waits());
			expect(dialog()).toContain(m.client_purge_silent());
			expect(dialog()).toContain(m.client_purge_why_person());
			expect(dialog(), 'a reason this page does not know').toContain(m.client_purge_why_unclear());
			expect(dialog()).toContain(m.client_purge_reach());
			button(m.client_purge_confirm(), 'dialog')?.click();
			await vi.waitFor(() => expect(state.confirmClientKeyPurge).toHaveBeenCalledExactlyOnceWith('u1', 'k1', 24));
			expect(state.setClientKeyPurge).not.toHaveBeenCalled();
		});

		it('saves other hours first and confirms nothing with them', async () => {
			state.purge = standing(null);
			open(24, false);
			choose('72');
			expect(button(m.client_purge_confirm(), 'dialog')).toBeUndefined();
			expect(document.querySelector('[data-part="purge-goes"]'), 'the list is of the saved hours').toBeNull();
			button(m.common_save(), 'dialog')?.click();
			await vi.waitFor(() => expect(state.setClientKeyPurge).toHaveBeenCalledExactlyOnceWith('u1', 'k1', 72));
			expect(state.confirmClientKeyPurge).not.toHaveBeenCalled();
		});

		it('counts what the server counts where the list ends before it', () => {
			state.purge = { ...(standing(null) as object), due: 640, deleting: 3, silent: 2 };
			open(24, false);
			expect(document.querySelector('[data-part="purge-goes"]')?.textContent).toBe(
				m.client_purge_goes({ count: 645, pictures: 3 })
			);
			expect(document.querySelector('[data-part="purge-unlisted"]')).not.toBeNull();
		});

		it('can be switched off, and asks no second time once confirmed', async () => {
			state.purge = standing('2026-12-20T00:00:00Z');
			open(24, true);
			expect(dialog()).toContain(m.client_purge_on());
			expect(button(m.client_purge_confirm(), 'dialog')).toBeUndefined();
			choose('');
			button(m.common_save(), 'dialog')?.click();
			await vi.waitFor(() => expect(state.setClientKeyPurge).toHaveBeenCalledExactlyOnceWith('u1', 'k1', null));
		});

		it('is only looked at by somebody who may not change the key', () => {
			state.purge = standing(null);
			open(24, false, false);
			expect(document.querySelector<HTMLSelectElement>('dialog select')?.disabled).toBe(true);
			expect(button(m.client_purge_confirm(), 'dialog')).toBeUndefined();
		});

		it('stay by default', () => {
			state.purge = { ...standing(null), delete_after_hours: null, sessions: [] };
			open(undefined, false);
			expect(document.querySelector('[data-part="client-key"]')?.textContent).toContain(m.client_purge_line_never());
			expect(button(m.client_purge_confirm(), 'dialog')).toBeUndefined();
		});
	});

	it('is offered only on your own account', () => {
		render(true, true, { canMint: true, userId: 'u2' });
		expect(button(m.client_key_new())).toBeUndefined();
	});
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
