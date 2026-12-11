import type { QueryClient } from '@tanstack/svelte-query';
import { endpoints } from '#lib/queries/endpoints.ts';
import { qk } from '#lib/queries/keys.ts';
import { hasFeature } from '#lib/features.svelte.ts';
import { isLive } from './live';

export { isLive };

export type Probe = () => Promise<boolean | number>;
export type Probes = Record<string, Probe>;

/** The tours and the first-run checklist read app state through the same
 *  query cache the pages use, so a guide never disagrees with the screen. */
export function createProbes(qc: QueryClient): Probes {
	const me = () => qc.fetchQuery({ queryKey: qk.me, queryFn: endpoints.me, staleTime: 5 * 60_000 });
	const accounts = () => qc.fetchQuery({ queryKey: qk.accounts, queryFn: endpoints.accounts });
	const pools = () =>
		hasFeature('account_sharing')
			? qc.fetchQuery({ queryKey: qk.accountPools, queryFn: endpoints.accountPools })
			: Promise.resolve([]);
	const sessions = () =>
		qc.fetchQuery({ queryKey: qk.sessions(false), queryFn: () => endpoints.sessions(false) });
	const dispatchers = () => qc.fetchQuery({ queryKey: qk.dispatchers, queryFn: endpoints.dispatchers });
	const machines = () =>
		hasFeature('machine_spawn')
			? qc.fetchQuery({ queryKey: qk.machineResources, queryFn: endpoints.machineResources })
			: Promise.resolve([]);
	return {
		'me.admin': async () => (await me()).role === 'admin',
		accounts: async () => (await accounts()).length > 0,
		pools: async () => (await pools()).length > 0,
		'machines.online': async () => (await machines()).some((m) => m.liveness === 'online'),
		'machines.enrolled': async () => (await machines()).length,
		dispatchers: async () => (await dispatchers()).length > 0,
		sessions: async () => (await sessions()).sessions.length > 0,
		'sessions.drafts': async () => (await sessions()).sessions.filter((s) => s.status === 'draft').length,
		'sessions.live': async () => (await sessions()).sessions.some(isLive)
	};
}
