import { redirect } from '@sveltejs/kit';
import { legacyProviderHref } from '#lib/components/organisms/accounts/account-page/account-nav.logic.ts';
import type { PageLoad } from './$types';

export const prerender = false;

export const load: PageLoad = ({ params, url }) => {
	const to = legacyProviderHref(params.id, url.searchParams);
	if (to) redirect(307, to);
};
