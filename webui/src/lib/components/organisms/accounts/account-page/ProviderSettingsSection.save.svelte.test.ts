// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { AccountProvider, OAuthAccount } from '#lib/queries/index.ts';

const actions = vi.hoisted(() => ({
	updateProvider: vi.fn(async (_a: string, id: string) => ({ id }) as unknown),
	moveProvider: vi.fn(async () => ({}))
}));
const catalog = vi.hoisted(() => ({ data: undefined as unknown, error: null }));
vi.mock('#lib/queries/index.ts', () => ({
	useAccountActions: () => actions,
	useAccountUsage: () => ({ data: undefined }),
	useLimitReset: () => vi.fn(),
	useSettingsCatalog: () => catalog,
	useUsageProbes: () => ({})
}));
vi.mock('$app/navigation', () => ({ beforeNavigate: vi.fn(), goto: vi.fn() }));
vi.mock('#lib/paraglide/messages.js', async (importOriginal) => {
	const real = (await importOriginal<{ m: Record<string, unknown> }>()).m;
	return { m: new Proxy(real, { get: (t, k: string) => t[k] ?? (() => k) }) };
});

import ProviderSettingsSection from './ProviderSettingsSection.svelte';
import type { PageId } from '../provider-drawer/pages.logic';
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
const account = { id: 'a1', name: 'work', user_id: 'u1', providers: [claude] } as unknown as OAuthAccount;

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	catalog.data = undefined;
	document.body.innerHTML = '';
	vi.clearAllMocks();
});

const button = (label: string) =>
	[...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === label)!;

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

describe('ProviderSettingsSection save', () => {
	const sent = () => actions.updateProvider.mock.calls[0] as unknown[];

	function merge(json: string) {
		const box = document.querySelector('textarea')!;
		box.value = json;
		box.dispatchEvent(new Event('input', { bubbles: true }));
		flushSync();
		button(m.providers_merge_json()).click();
		flushSync();
	}

	/** Props that can change while the section is mounted. */
	function render(selected: AccountProvider, initialPage: PageId = 'aliases') {
		const props = $state({
			account,
			selected,
			owned: true,
			initialPage,
			onpage: vi.fn(),
			onmoved: vi.fn()
		});
		comp = mount(ProviderSettingsSection, { target: document.body, props });
		flushSync();
		return props;
	}

	it('merged JSON without a row of its own can be saved', async () => {
		catalog.data = { keys: [], env: [], blocked: [], preset: { settings: {}, env: {} } };
		render(claude, 'advanced');
		merge('{ "editorMode": "vim" }');
		expect(saveBar()?.textContent).toContain('1');
		button('Save').click();
		await vi.waitFor(() => expect(actions.updateProvider).toHaveBeenCalledOnce());
		expect(sent()[2]).toEqual({ settings_json: { editorMode: 'vim' } });
	});

	it('an untouched form takes the row that arrives later', () => {
		const props = render(claude);
		props.selected = { ...claude, model_aliases: { slow: 'model-b' } };
		flushSync();
		const names = [...document.querySelectorAll<HTMLInputElement>(`input[aria-label="${m.a11y_alias_name()}"]`)];
		expect(names.map((i) => i.value)).toEqual(['slow']);
		expect(saveBar()).toBeNull();
	});

	it('an edited form keeps its values and sends only them', async () => {
		const props = render(claude);
		addAlias();
		props.selected = { ...claude, rate_limits: { rpm: 5, tpm: null } };
		flushSync();
		button('Save').click();
		await vi.waitFor(() => expect(actions.updateProvider).toHaveBeenCalledOnce());
		expect(sent()[2]).toEqual({ model_aliases: { fast: 'model-a' } });
	});
});
