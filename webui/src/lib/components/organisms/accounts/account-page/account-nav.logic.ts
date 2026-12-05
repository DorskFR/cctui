import type { AccountProvider, OAuthAccount } from '#lib/queries/index.ts';
import { isPageId, type PageId } from '../provider-drawer/pages.logic';

export const ACCOUNTS_HREF = '/accounts';

export interface Crumb {
	label: string;
	href?: string;
}

export function accountHref(accountId: string): string {
	return `${ACCOUNTS_HREF}/${accountId}`;
}

export function providerHref(accountId: string, providerId: string, page?: PageId): string {
	const base = `${ACCOUNTS_HREF}/${encodeURIComponent(accountId)}/providers/${encodeURIComponent(providerId)}`;
	return page ? `${base}/${page}` : base;
}

/** `?provider=…&page=…` links predate the provider route; they forward to it. */
export const ACCOUNT_SUBPAGES = ['env', 'guard', 'hooks', 'tokens'] as const;
export type AccountSubPage = (typeof ACCOUNT_SUBPAGES)[number];

export function subPageHref(accountId: string, sub: AccountSubPage): string {
	return `${ACCOUNTS_HREF}/${encodeURIComponent(accountId)}/${sub}`;
}

export function legacyProviderHref(accountId: string, search: URLSearchParams): string | null {
	const provider = search.get('provider');
	if (!provider) return null;
	return providerHref(accountId, provider, pageParam(search.get('page')));
}

export function accountCrumbs(
	accountId: string,
	labels: { accounts: string; account: string; leaf?: string }
): Crumb[] {
	const root: Crumb = { label: labels.accounts, href: ACCOUNTS_HREF };
	if (!labels.leaf) return [root, { label: labels.account }];
	return [root, { label: labels.account, href: accountHref(accountId) }, { label: labels.leaf }];
}

export function editableProviders(account: OAuthAccount, managed: boolean): AccountProvider[] {
	return managed ? [] : account.providers.filter((p) => !p.managed);
}

export function pageParam(raw: string | null | undefined): PageId | undefined {
	return raw && isPageId(raw) ? raw : undefined;
}
