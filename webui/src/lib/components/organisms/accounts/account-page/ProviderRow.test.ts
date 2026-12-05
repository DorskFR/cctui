// @vitest-environment happy-dom
import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { AccountProvider } from '#lib/queries/index.ts';

vi.mock('#lib/components/molecules/UsageBars.svelte', () => ({ default: () => {} }));

const { default: ProviderRow } = await import('./ProviderRow.svelte');

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const provider = {
	id: 'p1',
	account_id: 'acct',
	provider: 'anthropic',
	family: 'anthropic',
	models: null,
	managed: false,
	needs_reauth: false,
	soft_limits: null
} as unknown as AccountProvider;

describe('ProviderRow', () => {
	it('uses no class name a tsumikit global utility also styles', () => {
		const utilities = readFileSync('node_modules/@dorsk/tsumikit/dist/styles/utilities.css', 'utf8');
		const reserved = new Set([...utilities.matchAll(/\.([a-zA-Z][\w-]*)/g)].map((m) => m[1]));
		expect(reserved.has('row')).toBe(true);
		comp = mount(ProviderRow, { target: document.body, props: { provider } });
		flushSync();
		const row = document.querySelector<HTMLElement>('[data-journey="account-provider-row"]')!;
		const own = [row, ...row.querySelectorAll<HTMLElement>('[class*="svelte-"]')]
			.filter((el) => !el.closest('[data-tsu]'))
			.flatMap((el) => [...el.classList]);
		expect(own.length).toBeGreaterThan(2);
		expect(own.filter((c) => reserved.has(c))).toEqual([]);
	});

	it('links its header to the provider page with the chevron last', () => {
		comp = mount(ProviderRow, { target: document.body, props: { provider } });
		flushSync();
		const link = document.querySelector<HTMLAnchorElement>('[data-journey="account-provider-row"] > a')!;
		expect(link.getAttribute('href')).toBe('/accounts/acct/providers/p1');
		expect(link.lastElementChild?.querySelector('svg, [data-tsu="Icon"]')).not.toBeNull();
	});
});
