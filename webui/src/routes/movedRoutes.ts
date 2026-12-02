/** Top-level screens that became Settings pages. The old paths stay as
 *  permanent redirects so existing deep links and guides keep resolving. */
export const MOVED_ROUTES = {
	'/access': '/settings/instance#instance-users',
	'/dispatchers': '/settings/instance#instance-users'
} as const;

export const ACTIVITY_ROUTES = {
	'/inbox': 'inbox',
	'/events': 'event',
	'/dispatch-failures': 'dispatch'
} as const;

export function activityRedirect(from: keyof typeof ACTIVITY_ROUTES, search = ''): string {
	const params = new URLSearchParams(search);
	params.set('kind', ACTIVITY_ROUTES[from]);
	return `/activity?${params}`;
}
