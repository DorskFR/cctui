// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { mount, unmount, flushSync } from 'svelte';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { ProviderStatus } from '@bindings/ProviderStatus';

const versionData = {
	version: '0.11.0',
	commit_url: 'https://example.test/commit',
	instance_name: null as string | null,
	latest_version: null as string | null,
	latest_url: null as string | null,
	repo_url: 'https://example.test',
	self_update_ready: false,
	self_update_hook: null
};
const sessionsData = { sessions: [] as SessionListItem[] };
const providerData = { list: [] as ProviderStatus[] };

vi.mock('#lib/queries/index.ts', () => ({
	qk: { sessions: (a: boolean) => ['sessions', a], sessionsAll: ['sessions'] },
	useMe: () => ({ data: { user_name: 'dorsk', role: 'admin' } }),
	useVersion: () => ({ data: versionData }),
	useSessions: () => ({ data: sessionsData }),
	useAccounts: () => ({ data: [] }),
	useAllAccountsUsage: () => ({ data: [] }),
	useProviderStatus: () => ({ data: providerData.list }),
	useRedirectChips: () => ({ data: [] }),
	useMachineResources: () => ({ data: [] }),
	usePlugins: () => ({ data: [] })
}));
vi.mock('#lib/queries/workerJobs.ts', () => ({
	useWorkerJobs: () => ({ data: undefined }),
	useWorkerJobAnswers: () => ({ runAgain: vi.fn(), dismiss: vi.fn() })
}));
vi.mock('@tanstack/svelte-query', () => ({
	useQueryClient: () => ({ invalidateQueries: vi.fn(), setQueryData: vi.fn() })
}));
const { goto } = vi.hoisted(() => ({ goto: vi.fn() }));
vi.mock('$app/navigation', () => ({ goto }));
const where = vi.hoisted(() => ({ url: new URL('http://localhost/sessions') }));
vi.mock('$app/state', () => ({ page: where, navigating: { to: null } }));
const updated = vi.hoisted(() => ({ current: false }));
vi.mock('#lib/shell.svelte.ts', () => ({
	shell: {
		get fresh() {
			return updated.current;
		}
	}
}));
vi.mock('#lib/ws.svelte.ts', () => ({
	ws: {
		status: 'open',
		changeTick: 0,
		onListPatch: () => () => {},
		onMachineResources: () => () => {},
		onAccountUsage: () => () => {},
		onNotification: () => () => {},
		onNotificationsUnread: () => () => {},
		onWaitingChanged: () => () => {}
	}
}));
vi.mock('#lib/toast.svelte.ts', () => ({
	toasts: { ok: vi.fn(), info: vi.fn(), error: vi.fn() }
}));

vi.stubGlobal('__CLIENT_VERSION__', '0.11.0');

import { notify } from '#lib/notify.svelte.ts';
import { notifications } from '#lib/notifications.svelte.ts';
import { waiting } from '#lib/waiting.svelte.ts';
import { setCapabilitiesForTest } from '#lib/features.svelte.ts';
import Header from './Header.svelte';

let comp: ReturnType<typeof mount> | null = null;
function cleanup() {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
}
afterEach(() => {
	cleanup();
	setCapabilitiesForTest(null);
});

beforeEach(() => {
	goto.mockClear();
	where.url = new URL('http://localhost/sessions');
	versionData.latest_version = null;
	versionData.version = '0.11.0';
	sessionsData.sessions = [];
	providerData.list = [];
	notify.enabled = false;
	updated.current = false;
});

const render = () => {
	comp = mount(Header, { target: document.body });
	flushSync();
};

async function openUserMenu() {
	const panel = [...document.querySelectorAll('[popover]')].at(-1) as HTMLElement;
	panel.dispatchEvent(Object.assign(new Event('toggle'), { newState: 'open' }));
	flushSync();
	await Promise.resolve();
	flushSync();
}

const menuRows = () =>
	[...document.querySelectorAll('[role="menuitem"], [role="menuitemcheckbox"]')] as HTMLElement[];
const rowByText = (text: string) =>
	menuRows().find((r) => r.textContent?.includes(text)) ?? null;

describe('the system bar carries no ? button', () => {
	it('has no standalone guides button in the tail', () => {
		render();
		const tail = document.querySelector('.tail') as HTMLElement;
		const controls = [...tail.querySelectorAll('button, a')].map((el) => el.textContent?.trim());
		expect(controls).not.toContain('?');
		expect(tail.querySelector('a[href="/help"]')).toBeNull();
	});

	it('opens Help & guides from the user menu', async () => {
		render();
		await openUserMenu();
		const help = rowByText('Help & guides');
		expect(help).not.toBeNull();
		expect(rowByText('Getting started')).toBeNull();
		help?.click();
		expect(goto).toHaveBeenCalledWith('/help');
	});

	it('gives every menu row an icon', async () => {
		render();
		await openUserMenu();
		const rows = menuRows();
		expect(rows.length).toBeGreaterThan(0);
		for (const r of rows) expect(r.querySelector('svg')).not.toBeNull();
	});

	it('opens Settings from the user menu, which is the one way in', async () => {
		render();
		expect(document.querySelector('[data-journey="nav"][data-journey-key="settings"]')).toBeNull();
		await openUserMenu();
		const row = rowByText('Settings') as HTMLElement;
		row.click();
		expect(goto).toHaveBeenCalledWith('/settings');
	});

	it('marks the user button while Settings is open', () => {
		where.url = new URL('http://localhost/settings/appearance');
		render();
		expect(document.querySelector('header.hd .pill')?.classList.contains('here')).toBe(true);
	});
});

describe('appearance', () => {
	it('keeps the theme and text size pickers in the bar', () => {
		render();
		const prefs = document.querySelector('header.hd .tail .prefs') as HTMLElement;
		expect(prefs.querySelector('[data-tsu="ThemePicker"]')).not.toBeNull();
		expect(prefs.querySelector('[data-tsu="FontScalePicker"]')).not.toBeNull();
	});

	it('drops the Appearance row from the account menu', async () => {
		render();
		await openUserMenu();
		expect(rowByText('Appearance')).toBeNull();
	});
});

describe('notifications', () => {
	afterEach(() => {
		notifications.unread = 0;
	});

	it('puts the bell in the bar, between the pickers and the account menu', () => {
		render();
		const tail = document.querySelector('header.hd .tail') as HTMLElement;
		const bell = tail.querySelector('[data-tsu="NotificationCenter"] [aria-haspopup="dialog"]');
		expect(bell).not.toBeNull();
		const kids = [...tail.children];
		const at = (sel: string) => kids.findIndex((el) => el.matches(sel));
		expect(at('.prefs')).toBeLessThan(at('[data-tsu="NotificationCenter"]'));
		expect(at('[data-tsu="NotificationCenter"]')).toBeLessThan(at('.acct'));
	});

	it('badges what waits for the user on the bell, not the account pill', () => {
		notifications.unread = 8;
		waiting.items = ['a', 'b', 'c'].map((ref_id) => ({
			kind: 'user_action',
			ref_id,
			title: ref_id,
			cut: false,
			blocking: false,
			created_at: '2026-12-23T01:00:00Z'
		}));
		render();
		const bell = document.querySelector('[data-tsu="NotificationCenter"] [aria-haspopup="dialog"]') as HTMLElement;
		expect(bell.textContent).toContain('3');
		expect(document.querySelector('.pill [data-tsu="Badge"]')).toBeNull();
		waiting.items = [];
	});

	it('keeps notification rows out of the account menu', async () => {
		notifications.unread = 2;
		render();
		await openUserMenu();
		expect(menuRows().length).toBeGreaterThan(0);
		for (const r of menuRows()) expect(r.textContent).not.toMatch(/notif/i);
		expect(document.querySelector('[role="menuitemcheckbox"]')).toBeNull();
	});
});

describe('versions stay out of the bar', () => {
	it('prints no ui/srv version in the header', () => {
		render();
		const hd = document.querySelector('header.hd') as HTMLElement;
		expect(hd.querySelector('.vers')).toBeNull();
		expect(hd.textContent).not.toContain('srv v');
		expect(hd.querySelector('.new')).toBeNull();
	});

	it('shows no badge when the server runs another version but no newer ui was deployed', () => {
		vi.stubGlobal('__CLIENT_VERSION__', '0.33.0-beta.1');
		versionData.version = '0.32.0';
		render();
		expect(document.querySelector('header.hd .new')).toBeNull();
		vi.stubGlobal('__CLIENT_VERSION__', '0.11.0');
	});

	it('marks the logo once a newer ui build is deployed, and a tap on it reloads', async () => {
		const reload = vi.fn();
		vi.stubGlobal('location', { ...window.location, reload });
		vi.stubGlobal('fetch', vi.fn(async () => Response.json({ version: '0.12.0+1766500000000' })));
		const logo = () => document.querySelector('header.hd .lead a') as HTMLAnchorElement;
		const tap = () => {
			const click = new MouseEvent('click', { bubbles: true, cancelable: true });
			logo().dispatchEvent(click);
			return click.defaultPrevented;
		};
		render();
		expect(tap(), 'opens the sessions').toBe(false);
		expect(logo().title).toBe('Sessions');
		cleanup();

		updated.current = true;
		render();
		await vi.waitFor(() => expect(logo().title).toBe('New version 0.12.0, reload'));
		expect(logo().getAttribute('aria-label')).toBe('New version 0.12.0, reload');
		expect(document.querySelector('header.hd .new')).not.toBeNull();
		expect(reload).not.toHaveBeenCalled();
		expect(tap()).toBe(true);
		expect(reload).toHaveBeenCalledOnce();
		vi.unstubAllGlobals();
		vi.stubGlobal('__CLIENT_VERSION__', '0.11.0');
	});

	it('names a ui and server mismatch as plain text in the account menu', async () => {
		versionData.version = '0.12.0';
		render();
		await openUserMenu();
		expect(rowByText('ui v0.11.0 · srv v0.12.0')).not.toBeNull();
	});

	it('keeps the version in the account menu', async () => {
		render();
		await openUserMenu();
		expect(rowByText('v0.11.0')).not.toBeNull();
	});

	it('leaves an available update to the avatar dot', () => {
		versionData.latest_version = '0.12.0';
		render();
		expect(document.querySelector('.pill [data-tsu="Avatar"] [data-tsu="Dot"]')).not.toBeNull();
	});

	it('offers the update from the account menu when self-update is on', async () => {
		versionData.latest_version = '0.12.0';
		render();
		await openUserMenu();
		const row = rowByText('Newer version available: v0.12.0') as HTMLButtonElement;
		expect(row).not.toBeNull();
		expect(row.disabled).toBe(false);
	});

	it('still announces an update when self-update is off, as a plain row', async () => {
		setCapabilitiesForTest({ features: [], switchable: ['self_update'] });
		versionData.latest_version = '0.12.0';
		render();
		expect(document.querySelector('.pill [data-tsu="Avatar"] [data-tsu="Dot"]')).not.toBeNull();
		await openUserMenu();
		const row = rowByText('Newer version available: v0.12.0') as HTMLButtonElement;
		expect(row).not.toBeNull();
		expect(row.disabled).toBe(true);
	});

	it('drops the alert dot when there is no update', () => {
		render();
		expect(document.querySelector('.pill [data-tsu="Avatar"] [data-tsu="Dot"]')).toBeNull();
	});
});

describe('the user pill avatar', () => {
	it('carries the user initial and stays out of the accessibility tree', () => {
		render();
		const av = document.querySelector('.pill [data-tsu="Avatar"]') as HTMLElement;
		expect(av.textContent?.trim()).toBe('D');
		expect(av.getAttribute('aria-hidden')).toBe('true');
		expect(av.getAttribute('role')).toBeNull();
	});
});

const provider = (p: Partial<ProviderStatus>): ProviderStatus => ({
	family: 'anthropic',
	indicator: 'none',
	description: '',
	url: 'https://status.claude.com',
	components: [],
	incidents: [],
	...p
});

describe('provider status', () => {
	const alert = () => document.querySelector('[data-testid="provider-status-alert"]');

	it('keeps no status trigger in the bar tail', () => {
		providerData.list = [provider({ indicator: 'minor' })];
		render();
		const tail = document.querySelector('.tail') as HTMLElement;
		expect(tail.querySelector('[data-testid="provider-status-alert"], .ind')).toBeNull();
	});

	it('shows a warning icon beside the logo when a provider is degraded', () => {
		providerData.list = [
			provider({ indicator: 'minor' }),
			provider({ family: 'openai', indicator: 'minor' })
		];
		render();
		const icon = alert() as HTMLElement;
		expect(icon).not.toBeNull();
		expect(icon.closest('.lead')).not.toBeNull();
		expect(icon.dataset.tone).toBe('warn');
		expect(icon.querySelector('svg')).not.toBeNull();
		const button = icon.closest('button') as HTMLButtonElement;
		expect(button.getAttribute('aria-label')).toBe(
			'Provider status: Claude degraded, Codex degraded'
		);
	});

	it('turns the icon to danger on a major outage', () => {
		providerData.list = [provider({ indicator: 'major' })];
		render();
		expect((alert() as HTMLElement).dataset.tone).toBe('danger');
	});

	it('renders nothing when every provider is operational', () => {
		providerData.list = [
			provider({ indicator: 'none' }),
			provider({ family: 'openai', indicator: 'unknown' })
		];
		render();
		expect(alert()).toBeNull();
		expect(document.querySelector('.lead button')).toBeNull();
	});
});
