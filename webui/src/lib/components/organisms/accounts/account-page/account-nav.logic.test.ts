import { describe, expect, it } from 'vitest';
import type { AccountProvider, OAuthAccount } from '#lib/queries/index.ts';
import {
	ACCOUNTS_HREF,
	accountCrumbs,
	accountHref,
	editableProviders,
	legacyProviderHref,
	pageParam,
	providerHref,
	subPageHref
} from './account-nav.logic';

const prov = (id: string, managed = false) => ({ id, managed }) as unknown as AccountProvider;
const acct = (providers: AccountProvider[]) => ({ id: 'a1', providers }) as unknown as OAuthAccount;

describe('accountHref', () => {
	it('the account gear lands on the account page', () => {
		expect(accountHref('a1')).toBe('/accounts/a1');
	});

	it('back goes to the accounts list', () => {
		expect(ACCOUNTS_HREF).toBe('/accounts');
	});
});

describe('providerHref', () => {
	it('a provider gear lands on its own page', () => {
		expect(providerHref('a1', 'p1')).toBe('/accounts/a1/providers/p1');
	});

	it('appends the tab as the last path segment', () => {
		expect(providerHref('a1', 'p1', 'resets')).toBe('/accounts/a1/providers/p1/resets');
	});

	it('escapes ids so they stay one segment', () => {
		expect(providerHref('a/1', 'p 1')).toBe('/accounts/a%2F1/providers/p%201');
	});
});

describe('legacyProviderHref', () => {
	const q = (s: string) => new URLSearchParams(s);

	it('forwards a provider query to the provider page', () => {
		expect(legacyProviderHref('a1', q('provider=p1'))).toBe('/accounts/a1/providers/p1');
	});

	it('carries a known section as the tab and drops an unknown one', () => {
		expect(legacyProviderHref('a1', q('provider=p1&page=resets'))).toBe(
			'/accounts/a1/providers/p1/resets'
		);
		expect(legacyProviderHref('a1', q('provider=p1&page=nope'))).toBe('/accounts/a1/providers/p1');
	});

	it('leaves a plain account link alone', () => {
		expect(legacyProviderHref('a1', q(''))).toBeNull();
		expect(legacyProviderHref('a1', q('page=limits'))).toBeNull();
	});
});

describe('accountCrumbs', () => {
	const labels = { accounts: 'Accounts', account: 'alpha' };

	it('on the account page: Accounts › account, the account unlinked', () => {
		expect(accountCrumbs('a1', labels)).toEqual([
			{ label: 'Accounts', href: '/accounts' },
			{ label: 'alpha' }
		]);
	});

	it('on a provider page: every ancestor links one level up', () => {
		expect(accountCrumbs('a1', { ...labels, leaf: 'Claude' })).toEqual([
			{ label: 'Accounts', href: '/accounts' },
			{ label: 'alpha', href: '/accounts/a1' },
			{ label: 'Claude' }
		]);
	});

	it('on an account sub-page: Accounts › account › section, the account linked', () => {
		expect(accountCrumbs('a1', { ...labels, leaf: 'Environment' })).toEqual([
			{ label: 'Accounts', href: '/accounts' },
			{ label: 'alpha', href: '/accounts/a1' },
			{ label: 'Environment' }
		]);
	});
});

describe('subPageHref', () => {
	it('gives each account-wide section its own URL under the account', () => {
		expect(subPageHref('a1', 'env')).toBe('/accounts/a1/env');
		expect(subPageHref('a1', 'guard')).toBe('/accounts/a1/guard');
		expect(subPageHref('a1', 'hooks')).toBe('/accounts/a1/hooks');
		expect(subPageHref('a1', 'tokens')).toBe('/accounts/a1/tokens');
	});

	it('escapes the account id', () => {
		expect(subPageHref('a/1', 'env')).toBe('/accounts/a%2F1/env');
	});
});

describe('editableProviders', () => {
	it('drops managed providers', () => {
		expect(editableProviders(acct([prov('p1'), prov('p2', true)]), false).map((p) => p.id)).toEqual([
			'p1'
		]);
	});

	it('is empty for a managed account', () => {
		expect(editableProviders(acct([prov('p1')]), true)).toEqual([]);
	});
});

describe('pageParam', () => {
	it('accepts a known section and rejects anything else', () => {
		expect(pageParam('resets')).toBe('resets');
		expect(pageParam('nope')).toBeUndefined();
		expect(pageParam(null)).toBeUndefined();
		expect(pageParam(undefined)).toBeUndefined();
	});
});
