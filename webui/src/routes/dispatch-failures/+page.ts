import { redirect } from '@sveltejs/kit';
import { activityRedirect } from '../movedRoutes';

export const prerender = false;

export const load = ({ url }: { url: URL }) => {
	redirect(308, activityRedirect('/dispatch-failures', url.search));
};
