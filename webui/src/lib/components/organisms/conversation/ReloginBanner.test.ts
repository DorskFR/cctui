// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import ReloginBanner from './ReloginBanner.svelte';
import type { ReloginState } from './relogin.logic';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const refused = (over: Partial<ReloginState> = {}): ReloginState => ({
	accountId: 'acct-1',
	accountName: 'team-codex',
	provider: 'OpenAI',
	cause: 'upstream provider rejected the account\u2019s refreshed credentials',
	owner: true,
	ownerName: 'ops',
	...over
});

function render(relogin: ReloginState): HTMLElement {
	comp = mount(ReloginBanner, { target: document.body, props: { relogin } });
	flushSync();
	const banner = document.querySelector<HTMLElement>('[data-testid="relogin-banner"]');
	if (!banner) throw new Error('no relogin banner');
	return banner;
}

describe('ReloginBanner', () => {
	it('names the account, the provider and the cause', () => {
		const banner = render(refused());
		expect(banner.getAttribute('role')).toBe('alert');
		expect(banner.textContent).toContain('team-codex');
		expect(banner.textContent).toContain('OpenAI');
		expect(banner.textContent).toContain('refreshed credentials');
	});

	it('puts the cause and the hint in separate paragraphs', () => {
		for (const owner of [true, false]) {
			const banner = render(refused({ owner }));
			const cause = banner.querySelector('[data-testid="relogin-cause"]');
			const hint = banner.querySelector('[data-testid="relogin-hint"]');
			expect(cause?.tagName).toBe('P');
			expect(hint?.tagName).toBe('P');
			expect(cause?.contains(hint ?? null)).toBe(false);
			expect(hint?.contains(cause ?? null)).toBe(false);
			expect(cause?.textContent?.trim()).toBe(
				'Cause: upstream provider rejected the account\u2019s refreshed credentials'
			);
			if (comp) unmount(comp);
			comp = null;
			document.body.innerHTML = '';
		}
	});

	it('gives the owner a button to the account login', () => {
		const banner = render(refused());
		const open = banner.querySelector<HTMLAnchorElement>('[data-testid="relogin-open-account"]');
		expect(open).not.toBeNull();
		expect(open?.getAttribute('href')).toBe('/accounts/acct-1');
	});

	it('tells a grantee who to ask instead of offering the login', () => {
		const banner = render(refused({ owner: false, ownerName: 'ops' }));
		expect(banner.querySelector('[data-testid="relogin-open-account"]')).toBeNull();
		expect(banner.textContent).toContain('ask ops');
	});

	it('falls back to the owner when the grantee cannot see their name', () => {
		const banner = render(refused({ owner: false, ownerName: null }));
		expect(banner.querySelector('[data-testid="relogin-open-account"]')).toBeNull();
		expect(banner.textContent).toContain('ask its owner');
	});
});
