// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mount, unmount } from 'svelte';
import type { UserDispatcher } from '#lib/queries/index.ts';

const list = { isLoading: true, data: undefined as UserDispatcher[] | undefined };
const pools = { data: [] as { id: string; name: string }[] };
const rename = vi.fn();
const enroll = vi.fn(async () => ({ dispatcher_id: 'd', dispatcher_key: 'k', server_version: 'x', expires_at: null as string | null }));
type Me = { can_provision: boolean; sign_in: boolean; full_scopes: boolean; key_expires_at: string | null };
const me = { data: undefined as Me | undefined };
const signedIn: Me = { can_provision: true, sign_in: true, full_scopes: true, key_expires_at: '2027-01-11T03:52:50Z' };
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
import { setLocale } from '#lib/paraglide/runtime.js';
import { m } from '#lib/paraglide/messages.js';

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
		key_expires_at: null,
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

	it('renders rows with their actions, and the empty string when there are none', () => {
		list.isLoading = false;
		list.data = [row('a'), row('b')];
		comp = mount(DispatchersPanel, { target: document.body });
		const rows = document.querySelectorAll('tbody tr');
		expect(rows).toHaveLength(2);
		const buttons = [...rows[0].querySelectorAll('td[data-label="Name"] button')];
		expect(buttons.map((b) => b.textContent?.trim())).toEqual(['Rename', 'Remove']);
		expect(rows[0].querySelector('[aria-label^="More actions"]')).toBeNull();
		expect(rows[0].querySelector('td.dt-actions'), 'no hover-hidden kit actions cell').toBeNull();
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

		click(byText('tbody button', 'Rename'));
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
		me.data = signedIn;
		enroll.mockClear();
		const permanent = await openEnroll();
		expect(permanent.checked).toBe(true);
		expect(permanent.disabled).toBe(false);

		click(byText('[data-tsu="Modal"] button', 'Enroll'));
		await Promise.resolve();
		expect(enroll).toHaveBeenCalledWith(expect.objectContaining({ name: 'worker', permanent: true }));
	});

	it('disables it with the reason otherwise, and enrolls a key that lasts as long as the current one', async () => {
		me.data = { can_provision: false, sign_in: false, full_scopes: true, key_expires_at: null };
		enroll.mockClear();
		const permanent = await openEnroll();
		expect(permanent.checked).toBe(false);
		expect(permanent.disabled).toBe(true);
		expect(document.body.textContent).toContain('This key was minted, not signed in with.');
		const hints = [...document.querySelectorAll('[data-tsu="Modal"] .lifetime-hints p')].map((p) =>
			p.textContent?.trim()
		);
		expect(hints).toEqual([
			"The dispatcher's key never expires, and neither does your current key.",
			'A permanent key needs a sign-in: a passkey, your primary key or a device login. This key was minted, not signed in with.'
		]);

		click(byText('[data-tsu="Modal"] button', 'Enroll'));
		await Promise.resolve();
		expect(enroll).toHaveBeenCalledWith(expect.objectContaining({ permanent: false }));
	});
});

describe('the one-time key modal', () => {
	it('opens after an enroll with no toast over its Copy and Close buttons', async () => {
		list.isLoading = false;
		list.data = [];
		me.data = signedIn;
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

describe('the enroll form states the lifetime of the key it will enroll', () => {
	async function openWith(data: Me) {
		me.data = data;
		list.isLoading = false;
		list.data = [];
		comp = mount(DispatchersPanel, { target: document.body });
		click(byText('button', 'Enroll dispatcher'));
		await Promise.resolve();
		return document.querySelector('[data-tsu="Modal"] input[type="checkbox"]') as HTMLInputElement;
	}

	it('says permanent when ticked, and the session expiry once unticked', async () => {
		const permanent = await openWith(signedIn);
		expect(document.body.textContent).toContain("The dispatcher's key never expires: it keeps working");
		click(permanent);
		await Promise.resolve();
		expect(document.body.textContent).toContain("The dispatcher's key expires on");
		expect(document.body.textContent).toContain('2027');
	});

	it('names the missing scopes for a narrowed sign-in, and the date it will expire', async () => {
		await openWith({ can_provision: false, sign_in: true, full_scopes: false, key_expires_at: '2027-01-11T03:52:50Z' });
		expect(document.body.textContent).toContain('needs all of your account’s scopes, and this sign-in holds fewer');
		expect(document.body.textContent).toContain("The dispatcher's key expires on");
	});

	it('names both conditions when neither holds', async () => {
		await openWith({ can_provision: false, sign_in: false, full_scopes: false, key_expires_at: null });
		expect(document.body.textContent).toContain('This key is neither.');
	});
});

describe('the expiring-key warning', () => {
	it('points at the Permanent key option and the CLI flag', async () => {
		list.isLoading = false;
		list.data = [];
		me.data = { ...signedIn, can_provision: false, sign_in: false };
		enroll.mockResolvedValueOnce({
			dispatcher_id: 'd',
			dispatcher_key: 'k',
			server_version: 'x',
			expires_at: '2027-01-11T03:52:50Z'
		});
		comp = mount(DispatchersPanel, { target: document.body });
		click(byText('button', 'Enroll dispatcher'));
		await Promise.resolve();
		const name = document.querySelector('[data-tsu="Modal"] input:not([type="checkbox"])') as HTMLInputElement;
		name.value = 'worker';
		name.dispatchEvent(new Event('input', { bubbles: true }));
		click(byText('[data-tsu="Modal"] button', 'Enroll'));
		await vi.waitFor(() => expect(document.body.textContent).toContain('This key expires on'));

		expect(document.body.textContent).toContain('“Permanent key” ticked');
		expect(document.body.textContent).toContain('--permanent');
		expect(document.body.textContent).toContain(
			'a sign-in holding all of your scopes: a passkey, your primary key or a device login'
		);
		const callout = document.querySelector('[data-tsu="Modal"] [data-tsu="Callout"]');
		expect(callout?.textContent).toContain('It ends with the key you enrolled from.');
	});
});

describe('the Expires column', () => {
	it('shows Never, a warning countdown, Expired, or Unknown for each key', () => {
		list.isLoading = false;
		const day = 86_400_000;
		list.data = [
			row('never'),
			row('soon', { key_expires_at: new Date(Date.now() + 3 * day).toISOString() }),
			row('gone', { key_expires_at: new Date(Date.now() - day).toISOString() }),
			row('odd', { key_expires_at: 'not a date' }),
			row('absent', { key_expires_at: undefined } as unknown as Partial<UserDispatcher>)
		];
		comp = mount(DispatchersPanel, { target: document.body });
		const cell = (id: string) => {
			const tr = [...document.querySelectorAll('tbody tr')].find((r) => r.textContent?.includes(`worker-${id}`));
			return tr?.querySelector('td[data-label="Expires"]') as HTMLElement;
		};
		expect(cell('never').textContent?.trim()).toBe('Never');
		expect(cell('soon').querySelector('.badge-warn')?.textContent).toMatch(/in 3d|in 2d/);
		expect(cell('gone').querySelector('.badge-danger')?.textContent?.trim()).toBe('Expired');
		for (const id of ['odd', 'absent']) {
			expect(cell(id).querySelector('.badge-warn')).toBeNull();
			expect(cell(id).textContent?.trim()).toBe('Unknown');
		}
	});
});

describe('the one-time key modal callout', () => {
	it('stays hidden when the enrolled key never expires', async () => {
		list.isLoading = false;
		list.data = [];
		me.data = signedIn;
		comp = mount(DispatchersPanel, { target: document.body });
		click(byText('button', 'Enroll dispatcher'));
		await Promise.resolve();
		const name = document.querySelector('[data-tsu="Modal"] input:not([type="checkbox"])') as HTMLInputElement;
		name.value = 'worker';
		name.dispatchEvent(new Event('input', { bubbles: true }));
		click(byText('[data-tsu="Modal"] button', 'Enroll'));
		await vi.waitFor(() => expect(document.body.textContent).toContain('Dispatcher enrolled'));
		expect(document.body.textContent).not.toContain('This key expires on');
	});
});

describe('relative times', () => {
	afterEach(() => setLocale('en', { reload: false }));

	it('follow the UI language in the Expires and Last seen columns', () => {
		setLocale('fr', { reload: false });
		list.isLoading = false;
		list.data = [
			row('soon', {
				key_expires_at: new Date(Date.now() + 3 * 86_400_000 + 60_000).toISOString(),
				last_seen_at: new Date(Date.now() - 60_000).toISOString()
			})
		];
		comp = mount(DispatchersPanel, { target: document.body });
		const text = (sel: string) => document.querySelector(sel)?.textContent?.replace(/\s+/g, ' ').trim();
		expect(text('tbody .badge-warn')).toBe('dans 3 j');
		expect(document.body.textContent?.replace(/\s+/g, ' ')).toContain('il y a 1 min');
		expect(document.body.textContent).not.toMatch(/\bago\b|\bin 3d\b/);
	});
});

describe('the French name of dispatchers', () => {
	it('is the same in the settings sheet title and the panel', () => {
		setLocale('fr', { reload: false });
		try {
			expect(m.settings_nav_dispatchers()).toBe(m.dispatch_heading());
		} finally {
			setLocale('en', { reload: false });
		}
	});
});

describe('the status of an expired key', () => {
	it('shows key expired, not a green connected, while the socket is still open', () => {
		list.isLoading = false;
		list.data = [
			row('gone', {
				connected: true,
				liveness: 'online',
				key_expires_at: new Date(Date.now() - 60_000).toISOString()
			} as Partial<UserDispatcher>)
		];
		comp = mount(DispatchersPanel, { target: document.body });
		const status = document.querySelector('td[data-label="Status"] [data-tsu="Badge"]');
		expect(status?.textContent?.trim()).toBe('key expired');
		expect(status?.classList.contains('badge-ok')).toBe(false);
		expect(status?.classList.contains('badge-danger')).toBe(true);
	});
});

describe('a date the browser cannot read', () => {
	it('still reveals the one-time key, with the date as given', async () => {
		list.isLoading = false;
		list.data = [];
		me.data = signedIn;
		enroll.mockResolvedValueOnce({
			dispatcher_id: 'd',
			dispatcher_key: 'the-key',
			server_version: 'x',
			expires_at: '2027-01-11T03:52:50.123456789+09:00[Asia/Tokyo]'
		});
		comp = mount(DispatchersPanel, { target: document.body });
		click(byText('button', 'Enroll dispatcher'));
		await Promise.resolve();
		const name = document.querySelector('[data-tsu="Modal"] input:not([type="checkbox"])') as HTMLInputElement;
		name.value = 'worker';
		name.dispatchEvent(new Event('input', { bubbles: true }));
		click(byText('[data-tsu="Modal"] button', 'Enroll'));
		await vi.waitFor(() => expect(document.body.textContent).toContain('the-key'));
		expect(document.body.textContent).toContain('This key expires on 2027-01-11T03:52:50.123456789+09:00[Asia/Tokyo]');
	});
});

describe('the enroll scope refusal', () => {
	it('names the enroll scope when the account lacks it', async () => {
		me.data = { can_provision: false, sign_in: true, full_scopes: true, key_expires_at: null };
		list.isLoading = false;
		list.data = [];
		comp = mount(DispatchersPanel, { target: document.body });
		click(byText('button', 'Enroll dispatcher'));
		await Promise.resolve();
		expect(document.body.textContent).toContain('A permanent key needs the enroll scope, which your account doesn’t have.');
		expect(document.body.textContent).not.toContain('this sign-in holds fewer');
	});
});

describe('v4 re-shoot fixes', () => {
	function mountRows(rows: UserDispatcher[]) {
		list.isLoading = false;
		list.data = rows;
		comp = mount(DispatchersPanel, { target: document.body });
	}

	it('never shows Last seen in the future when the server clock runs ahead', () => {
		mountRows([row('ahead', { last_seen_at: new Date(Date.now() + 2_000).toISOString() })]);
		const seen = document.querySelector('td[data-label="Last seen"]');
		expect(seen?.textContent?.trim()).toBe('0s ago');
	});

	it('gives a truncated name its full text as a tooltip', () => {
		const long = 'gpu-cluster-tokyo-a100-nightly-batch-dispatcher';
		mountRows([row('x', { name: long })]);
		const name = document.querySelector('td[data-label="Name"] [title]');
		expect(name?.getAttribute('title')).toBe(long);
	});

	it('places Enroll dispatcher beside the description, not on a row of its own', () => {
		mountRows([]);
		const button = byText('button', 'Enroll dispatcher');
		const intro = button?.closest('.intro');
		expect(intro?.textContent).toContain('/dispatch');
	});

	it('keeps the CLI flag in one unbreakable code span', async () => {
		me.data = { ...signedIn, can_provision: false, sign_in: false };
		enroll.mockResolvedValueOnce({
			dispatcher_id: 'd',
			dispatcher_key: 'k',
			server_version: 'x',
			expires_at: '2027-01-11T03:52:50Z'
		});
		mountRows([]);
		click(byText('button', 'Enroll dispatcher'));
		await Promise.resolve();
		const name = document.querySelector('[data-tsu="Modal"] input:not([type="checkbox"])') as HTMLInputElement;
		name.value = 'worker';
		name.dispatchEvent(new Event('input', { bubbles: true }));
		click(byText('[data-tsu="Modal"] button', 'Enroll'));
		await vi.waitFor(() => expect(document.body.textContent).toContain('This key expires on'));
		const flag = byText('[data-tsu="Callout"] .v-code', '--permanent');
		expect(flag?.classList.contains('nowrap')).toBe(true);
	});

	it('names Settings the same way in the French nav and page title', () => {
		setLocale('fr', { reload: false });
		try {
			expect(m.settings_title()).toBe(m.nav_settings());
		} finally {
			setLocale('en', { reload: false });
		}
	});
});
