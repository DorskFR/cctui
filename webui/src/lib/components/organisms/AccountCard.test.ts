// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { AccountPoolView } from '@bindings/AccountPoolView';
import type { OAuthAccount } from '#lib/queries/index.ts';

const degraded = {
	family: 'anthropic',
	indicator: 'minor',
	description: 'Elevated errors',
	url: 'https://status.example.test',
	components: [{ name: 'API', status: 'degraded_performance' }],
	incidents: []
};

const update = vi.fn(async () => ({}));
let shares: { user_name: string }[] = [];

vi.mock('#lib/queries/index.ts', () => ({
	useAllAccountsUsage: () => ({
		data: [
			{ account: 'acct', provider: 'anthropic', windows: [], provider_status: degraded },
			{ account: 'acct', provider: 'openai', windows: [], provider_status: degraded }
		]
	}),
	useResourceShares: () => ({
		get data() {
			return shares;
		}
	}),
	useAccountActions: () => ({ update })
}));
vi.mock('#lib/components/organisms/accounts/ProviderColumn.svelte', () => ({ default: () => {} }));
vi.mock('#lib/components/molecules/ResourceShares.svelte', () => ({ default: () => {} }));

const { default: AccountCard } = await import('./AccountCard.svelte');

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	shares = [];
	update.mockClear();
	document.body.innerHTML = '';
});

const account = {
	id: 'acct',
	name: 'alpha',
	emoji: null,
	user_name: 'owner',
	pool_eligible: true,
	providers: [
		{ id: 'p1', account_id: 'acct', provider: 'anthropic', family: 'anthropic' },
		{ id: 'p2', account_id: 'acct', provider: 'openai', family: 'openai' }
	],
	created_at: '2026-01-01T00:00:00Z'
} as unknown as OAuthAccount;

describe.each([
	['dock', true],
	['accounts page', false]
])('AccountCard head (%s)', (_, compact) => {
	it('shows no per-account provider status even while a provider is degraded', () => {
		comp = mount(AccountCard, { target: document.body, props: { account, compact, showOwner: true } });
		flushSync();
		const head = document.querySelector('header.head') as HTMLElement;
		expect(head.textContent).toContain('alpha');
		expect(head.querySelector('a[href^="https://status."]')).toBeNull();
		expect(head.textContent).not.toMatch(/Claude|Codex/);
	});
});

async function openMenu() {
	const trigger = document.querySelector('[data-journey="account-menu"] [popovertarget]') as HTMLElement;
	const panel = document.getElementById(trigger.getAttribute('popovertarget') ?? '') as HTMLElement;
	expect(panel).not.toBeNull();
	panel.dispatchEvent(Object.assign(new Event('toggle'), { newState: 'open' }));
	flushSync();
	await Promise.resolve();
	flushSync();
}

const menuLabels = () =>
	[...document.querySelectorAll('[role="menuitem"]')].map((r) => r.textContent?.trim() ?? '');
const offers = (label: string) => menuLabels().some((l) => l === label || l.endsWith(label));

describe('AccountCard menu ownership', () => {
	const props = { account, compact: false, canAddProvider: true, onedit: vi.fn(), onremove: vi.fn(), onaddprovider: vi.fn() };

	it('offers the owner edit, add-provider and delete', async () => {
		comp = mount(AccountCard, { target: document.body, props: { ...props, owned: true } });
		flushSync();
		await openMenu();
		expect(offers('Edit')).toBe(true);
		expect(offers('Add provider')).toBe(true);
		expect(offers('Delete')).toBe(true);
		expect(offers('View')).toBe(false);
	});

	it('gives a non-owner of a shared account no menu and no way to the account page', () => {
		const onedit = vi.fn();
		comp = mount(AccountCard, { target: document.body, props: { ...props, onedit, owned: false } });
		flushSync();
		expect(document.querySelector('[data-journey="account-menu"]')).toBeNull();
		expect(document.querySelector('article.acct a[href^="/accounts/acct"]')).toBeNull();
		const head = document.querySelector('header.head') as HTMLElement;
		head.click();
		head.querySelector('h2')?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
		expect(onedit).not.toHaveBeenCalled();
	});

	it('keeps a non-owner off the account page when the menu has pool moves', async () => {
		const pools = [{ id: 'pl-2', name: 'team' }] as unknown as AccountPoolView[];
		comp = mount(AccountCard, { target: document.body, props: { ...props, pools, owned: false } });
		flushSync();
		await openMenu();
		expect(offers('team')).toBe(true);
		expect(offers('View')).toBe(false);
		expect(offers('Edit')).toBe(false);
		expect(offers('Delete')).toBe(false);
		expect(offers('Add provider')).toBe(false);
	});
});

const footer = () => (document.querySelector('footer.foot') as HTMLElement).textContent ?? '';

describe('AccountCard footer', () => {
	it('names the owner of an account shared with me', () => {
		comp = mount(AccountCard, { target: document.body, props: { account, owned: false } });
		flushSync();
		expect(document.querySelector('[data-testid="acct-shared-by"]')?.textContent).toMatch(/Shared by\s+owner/);
	});

	it('lists who an owned account is shared with, and no owner line', () => {
		shares = [{ user_name: 'n8n' }, { user_name: 'tonbo' }];
		comp = mount(AccountCard, { target: document.body, props: { account, owned: true, canShare: true } });
		flushSync();
		expect(footer()).toMatch(/Shared with\s+n8n, tonbo/);
		expect(footer()).toContain('Manage sharing');
		expect(document.querySelector('[data-testid="acct-shared-by"]')).toBeNull();
	});

	it('marks an account excluded from pools, and only that one', () => {
		comp = mount(AccountCard, { target: document.body, props: { account: { ...account, pool_eligible: false }, owned: true } });
		flushSync();
		expect(document.querySelector('[data-testid="acct-pool-excluded"]')?.textContent).toContain('Excluded from pools');
		unmount(comp);
		comp = mount(AccountCard, { target: document.body, props: { account, owned: true } });
		flushSync();
		expect(document.querySelector('[data-testid="acct-pool-excluded"]')).toBeNull();
	});
});

describe('AccountCard pool eligibility toggle', () => {
	const click = (label: string) =>
		([...document.querySelectorAll('[role="menuitem"]')] as HTMLElement[])
			.find((r) => (r.textContent?.trim() ?? '').endsWith(label))
			?.click();

	it('lets the owner exclude an eligible account from pools', async () => {
		comp = mount(AccountCard, { target: document.body, props: { account, owned: true } });
		flushSync();
		await openMenu();
		expect(offers('Include in pools')).toBe(false);
		click('Exclude from pools');
		expect(update).toHaveBeenCalledWith('acct', { pool_eligible: false });
	});

	it('lets the owner bring an excluded account back into pools', async () => {
		comp = mount(AccountCard, { target: document.body, props: { account: { ...account, pool_eligible: false }, owned: true } });
		flushSync();
		await openMenu();
		click('Include in pools');
		expect(update).toHaveBeenCalledWith('acct', { pool_eligible: true });
	});

	it('offers no pool toggle on an account shared with me', async () => {
		const pools = [{ id: 'pl-2', name: 'team' }] as unknown as AccountPoolView[];
		comp = mount(AccountCard, { target: document.body, props: { account, pools, owned: false } });
		flushSync();
		await openMenu();
		expect(offers('Exclude from pools')).toBe(false);
		expect(offers('Include in pools')).toBe(false);
	});
});
