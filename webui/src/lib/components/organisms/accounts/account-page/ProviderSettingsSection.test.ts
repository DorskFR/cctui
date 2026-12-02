// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { AccountProvider, OAuthAccount } from '#lib/queries/index.ts';

const actions = vi.hoisted(() => ({
	updateProvider: vi.fn(async (_a: string, id: string) => ({ id }) as unknown),
	moveProvider: vi.fn(async () => ({}))
}));
vi.mock('#lib/queries/index.ts', () => ({
	useAccountActions: () => actions,
	useAccountUsage: () => ({ data: undefined }),
	useLimitReset: () => vi.fn(),
	useSettingsCatalog: () => ({ data: undefined, error: null }),
	useUsageProbes: () => ({})
}));
vi.mock('$app/navigation', () => ({ beforeNavigate: vi.fn(), goto: vi.fn() }));
vi.mock('#lib/paraglide/messages.js', async (importOriginal) => {
	const real = (await importOriginal<{ m: Record<string, unknown> }>()).m;
	return { m: new Proxy(real, { get: (t, k: string) => t[k] ?? (() => k) }) };
});

import ProviderSettingsSection from './ProviderSettingsSection.svelte';
import { m } from '#lib/paraglide/messages.js';

const prov = (id: string, provider: string): AccountProvider =>
	({
		id,
		account_id: 'a1',
		provider,
		family: provider,
		managed: false,
		soft_limits: null,
		model_aliases: {},
		models: []
	}) as unknown as AccountProvider;
const claude = prov('p1', 'anthropic');
const codex = prov('p2', 'openai');
const account = { id: 'a1', name: 'work', user_id: 'u1', providers: [claude, codex] } as unknown as OAuthAccount;

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	vi.clearAllMocks();
});

function render(props: Record<string, unknown>) {
	const onpage = vi.fn();
	const onmoved = vi.fn();
	comp = mount(ProviderSettingsSection, {
		target: document.body,
		props: { account, selected: claude, owned: true, onpage, onmoved, ...props }
	});
	flushSync();
	return { onpage, onmoved };
}

const tabs = () => [...document.querySelectorAll<HTMLElement>('[role="tab"]')];
const button = (label: string) =>
	[...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === label)!;
const activeNav = () =>
	[...document.querySelectorAll('[aria-current="page"], .active')].map((e) => e.textContent?.trim());

function fill(label: string, value: string) {
	const input = [...document.querySelectorAll<HTMLInputElement>(`input[aria-label="${label}"]`)].at(-1);
	if (!input) throw new Error(`no input ${label}`);
	input.value = value;
	input.dispatchEvent(new Event('input', { bubbles: true }));
	flushSync();
}

function addAlias() {
	button(m.accounts_add_alias()).click();
	flushSync();
	fill(m.a11y_alias_name(), 'fast');
	fill(m.a11y_alias_model(), 'model-a');
}

const saveBar = () => document.querySelector('[data-journey="save-bar"]');

describe('ProviderSettingsSection', () => {
	it('renders the settings inline on the account page, not in a dialog', () => {
		render({});
		const section = document.getElementById('provider-settings');
		expect(section).not.toBeNull();
		expect(section?.closest('dialog')).toBeNull();
		expect(document.querySelector('dialog[open]')).toBeNull();
	});

	it('offers no switch to the other provider of the account', () => {
		render({});
		expect(tabs()).toHaveLength(0);
		expect(document.body.textContent).not.toContain('Codex');
	});

	it('reports the picked section so the page can put it in the URL', () => {
		const { onpage } = render({});
		[...document.querySelectorAll('button')].find((b) => b.textContent?.includes('Aliases'))?.click();
		flushSync();
		expect(onpage).toHaveBeenCalledWith('aliases');
	});

	it('opens on Limits by default', () => {
		render({});
		expect(activeNav().some((t) => t?.includes('Limits'))).toBe(true);
		expect(activeNav().some((t) => t?.includes('Aliases'))).toBe(false);
	});

	it('lands on the deep-linked section', () => {
		render({ initialPage: 'aliases' });
		expect(activeNav().some((t) => t?.includes('Aliases'))).toBe(true);
		expect(activeNav().some((t) => t?.includes('Limits'))).toBe(false);
	});

	it('shows no save bar until a setting changes, then counts the changes', () => {
		render({ initialPage: 'aliases' });
		expect(saveBar()).toBeNull();
		addAlias();
		expect(saveBar()?.textContent).toContain('1');
	});

	it('discard drops the edits and hides the save bar', () => {
		render({ initialPage: 'aliases' });
		addAlias();
		button('Discard').click();
		flushSync();
		expect(saveBar()).toBeNull();
	});

	it('saving keeps the page open instead of navigating away', async () => {
		const { onmoved } = render({ initialPage: 'aliases' });
		addAlias();
		button('Save').click();
		await vi.waitFor(() => expect(actions.updateProvider).toHaveBeenCalledOnce());
		expect(actions.updateProvider.mock.calls[0].slice(0, 2)).toEqual(['a1', 'p1']);
		expect(onmoved).not.toHaveBeenCalled();
		expect(document.getElementById('provider-settings')).not.toBeNull();
	});
});

describe('ProviderSettingsSection ownership', () => {
	const onremove = () => Promise.resolve();
	const saveButton = () => [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Save');
	const readonlyNote = () => document.querySelector('[data-journey="provider-settings-readonly"]');

	it('gives the owner the settings editor and the remove action', () => {
		render({ onremove, initialPage: 'aliases' });
		expect(button(m.accounts_add_alias())).toBeDefined();
		expect(document.querySelector('[data-journey="provider-danger"]')).not.toBeNull();
		expect(readonlyNote()).toBeNull();
	});

	it('shows a non-owner read-only settings with no save or remove action', () => {
		render({ owned: false, onremove });
		expect(saveButton()).toBeUndefined();
		expect(document.querySelector('[data-journey="provider-danger"]')).toBeNull();
		expect(readonlyNote()).not.toBeNull();
		expect(actions.updateProvider).not.toHaveBeenCalled();
	});
});
