// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mount, unmount } from 'svelte';
import type { UserDispatcher } from '#lib/queries/index.ts';

const list = { isLoading: true, data: undefined as UserDispatcher[] | undefined };
const pools = { data: [] as { id: string; name: string }[] };
const rename = vi.fn();
const enroll = vi.fn(async () => ({ dispatcher_id: 'd', dispatcher_key: 'k', server_version: 'x', expires_at: null }));
const me = { data: undefined as { can_provision: boolean } | undefined };
vi.mock('#lib/queries/index.ts', () => ({
	useUserDispatchers: () => list,
	useDispatcherActions: () => ({ enroll, rename, remove: vi.fn() }),
	useMe: () => me,
	useAccounts: () => ({ data: [] }),
	useAccountPools: () => pools,
	primaryProvider: () => null
}));
vi.mock('#lib/toast.svelte.ts', () => ({ toasts: { ok: vi.fn(), error: vi.fn() } }));

import DispatchersPanel from './DispatchersPanel.svelte';
import { toasts } from '#lib/toast.svelte.ts';

let comp: ReturnType<typeof mount> | null = null;
function cleanup() {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
}
afterEach(cleanup);

const row = (id: string, binding: Partial<UserDispatcher> = {}): UserDispatcher =>
	({
		id,
		name: `worker-${id}`,
		kind: 'docker',
		key_preview: 'abc…',
		last_seen_at: null,
		enabled: true,
		default_account: null,
		default_pool: null,
		...binding
	}) as unknown as UserDispatcher;

const click = (el: Element | null | undefined) => (el as HTMLElement).click();
const byText = (sel: string, text: string) =>
	[...document.querySelectorAll(sel)].find((e) => e.textContent?.trim() === text);

describe('DispatchersPanel renders a kit DataTable', () => {
	it('shows the DataTable loading row while the query is pending', () => {
		list.isLoading = true;
		list.data = undefined;
		comp = mount(DispatchersPanel, { target: document.body });
		const table = document.querySelector('[data-tsu="DataTable"]');
		expect(table?.getAttribute('aria-busy')).toBe('true');
		expect(document.querySelector('tr[data-part="skeleton"]')).not.toBeNull();
		expect(document.querySelector('table.disp, .placeholder')).toBeNull();
	});

	it('renders rows with a rowActions cell and the empty string when there are none', () => {
		list.isLoading = false;
		list.data = [row('a'), row('b')];
		comp = mount(DispatchersPanel, { target: document.body });
		const rows = document.querySelectorAll('tbody tr');
		expect(rows).toHaveLength(2);
		const actions = [...rows[0].querySelectorAll('td:last-child button')].map((b) => b.textContent?.trim());
		expect(actions).toEqual(['Rename', 'Remove']);
		cleanup();

		list.data = [];
		comp = mount(DispatchersPanel, { target: document.body });
		expect(document.body.textContent).toContain('No dispatchers enrolled yet.');
	});
});

describe('the default binding picker', () => {
	it('offers pools and accounts, preselects the bound pool, and saves it', async () => {
		list.isLoading = false;
		list.data = [row('a', { default_pool: 'work' } as Partial<UserDispatcher>)];
		pools.data = [{ id: 'p1', name: 'work' }];
		comp = mount(DispatchersPanel, { target: document.body });

		click(byText('td:last-child button', 'Rename'));
		await Promise.resolve();

		const groups = [...document.querySelectorAll('optgroup')].map((g) => g.label);
		expect(groups).toEqual(['Pools', 'Accounts']);
		const select = document.querySelector('[data-tsu="Modal"] select') as HTMLSelectElement;
		expect(select.value).toBe('pool\u0000work');

		click(byText('button', 'Save'));
		await Promise.resolve();
		expect(rename).toHaveBeenCalledWith('a', {
			name: 'worker-a',
			default_account: '',
			default_pool: 'work'
		});
	});
});

describe('the enroll form offers a permanent key only to a session that may provision', () => {
	async function openEnroll() {
		list.isLoading = false;
		list.data = [];
		comp = mount(DispatchersPanel, { target: document.body });
		click(byText('button', 'Enroll dispatcher'));
		await Promise.resolve();
		const name = document.querySelector('[data-tsu="Modal"] input:not([type="checkbox"])') as HTMLInputElement;
		name.value = 'worker';
		name.dispatchEvent(new Event('input', { bubbles: true }));
		return document.querySelector('[data-tsu="Modal"] input[type="checkbox"]') as HTMLInputElement;
	}

	it('preselects it for a qualifying session and sends it', async () => {
		me.data = { can_provision: true };
		enroll.mockClear();
		const permanent = await openEnroll();
		expect(permanent.checked).toBe(true);
		expect(permanent.disabled).toBe(false);

		click(byText('[data-tsu="Modal"] button', 'Enroll'));
		await Promise.resolve();
		expect(enroll).toHaveBeenCalledWith(expect.objectContaining({ name: 'worker', permanent: true }));
	});

	it('disables it with the reason otherwise, and enrolls a key that expires', async () => {
		me.data = { can_provision: false };
		enroll.mockClear();
		const permanent = await openEnroll();
		expect(permanent.checked).toBe(false);
		expect(permanent.disabled).toBe(true);
		expect(document.body.textContent).toContain('Not available from this session');

		click(byText('[data-tsu="Modal"] button', 'Enroll'));
		await Promise.resolve();
		expect(enroll).toHaveBeenCalledWith(expect.objectContaining({ permanent: false }));
	});
});

describe('the one-time key modal', () => {
	it('opens after an enroll with no toast over its Copy and Close buttons', async () => {
		list.isLoading = false;
		list.data = [];
		me.data = { can_provision: true };
		vi.mocked(toasts.ok).mockClear();
		comp = mount(DispatchersPanel, { target: document.body });
		click(byText('button', 'Enroll dispatcher'));
		await Promise.resolve();
		const name = document.querySelector('[data-tsu="Modal"] input:not([type="checkbox"])') as HTMLInputElement;
		name.value = 'worker';
		name.dispatchEvent(new Event('input', { bubbles: true }));
		click(byText('[data-tsu="Modal"] button', 'Enroll'));
		await vi.waitFor(() => expect(document.body.textContent).toContain('Dispatcher enrolled'));

		expect(byText('[data-tsu="Modal"] button', 'Copy')).toBeDefined();
		expect(toasts.ok).not.toHaveBeenCalled();
	});
});
