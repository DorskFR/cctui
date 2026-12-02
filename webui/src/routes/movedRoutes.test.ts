import { describe, expect, it } from 'vitest';
import { isRedirect } from '@sveltejs/kit';
import { load as loadAccess } from './access/+page';
import { load as loadDispatchers } from './dispatchers/+page';
import { load as loadEvents } from './events/+page';
import { load as loadInbox } from './inbox/+page';
import { load as loadDispatchFailures } from './dispatch-failures/+page';
import { ACTIVITY_ROUTES, MOVED_ROUTES, activityRedirect } from './movedRoutes';
import { KINDS, parseFilters } from './activity/activity.logic';
import {
	isSettingsPage,
	SETTINGS_SECTIONS,
	settingsRedirect
} from '#lib/components/organisms/settings/settings.logic.ts';

function target(load: () => void): { status: number; location: string } {
	try {
		load();
	} catch (e) {
		if (isRedirect(e)) return { status: e.status, location: e.location };
		throw e;
	}
	throw new Error('expected a redirect');
}

describe('the screens that moved under Settings', () => {
	it.each([
		['/access', loadAccess],
		['/dispatchers', loadDispatchers]
	] as const)('forwards %s permanently, on the server', (from, load) => {
		expect(target(load)).toEqual({ status: 308, location: MOVED_ROUTES[from] });
	});

	it('points every old path at a settings page that exists', () => {
		for (const to of Object.values(MOVED_ROUTES)) {
			expect(to.startsWith('/settings/')).toBe(true);
			const [slug, section] = to.slice('/settings/'.length).split('#');
			expect(settingsRedirect(slug), to).toBeNull();
			if (section) {
				expect(isSettingsPage(slug), to).toBe(true);
				if (isSettingsPage(slug)) expect(SETTINGS_SECTIONS[slug], to).toContain(section);
			}
		}
	});
});

describe('the logs folded into the Activity page', () => {
	const at = (path: string) => ({ url: new URL(`https://cctui.test${path}`) });

	it.each([
		['/inbox', loadInbox, 'inbox'],
		['/events', loadEvents, 'event'],
		['/dispatch-failures', loadDispatchFailures, 'dispatch']
	] as const)('forwards %s permanently to Activity filtered on its kind', (from, load, kind) => {
		const to = target(() => load(at(from)));
		expect(to.status).toBe(308);
		const url = new URL(to.location, 'https://cctui.test');
		expect(url.pathname).toBe('/activity');
		expect(parseFilters(url.searchParams).kinds).toEqual([kind]);
	});

	it('keeps a dispatch record deep link through the redirect', () => {
		const to = target(() => loadDispatchFailures(at('/dispatch-failures?record=d-1')));
		const params = new URL(to.location, 'https://cctui.test').searchParams;
		expect(params.get('record')).toBe('d-1');
		expect(params.get('kind')).toBe('dispatch');
	});

	it('replaces a stale kind instead of stacking it', () => {
		expect(activityRedirect('/inbox', '?kind=event&q=deploy')).toBe('/activity?kind=inbox&q=deploy');
	});

	it('only names kinds the Activity page knows', () => {
		for (const kind of Object.values(ACTIVITY_ROUTES)) expect(KINDS).toContain(kind);
	});
});
