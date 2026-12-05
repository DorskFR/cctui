import { createInfiniteQuery, createQuery, useQueryClient } from '@tanstack/svelte-query';
import type { ActivityPage } from '@bindings/ActivityPage';
import { path } from '@bindings/routes';
import { api } from '#lib/api.ts';
import { endpoints } from '#lib/queries/endpoints.ts';
import { qk } from '#lib/queries/keys.ts';
import { activityParams, type ActivityFilters } from './activity.logic';

export const PAGE = 50;

export const activityPage = (f: ActivityFilters, cursor: string | null) =>
	api.get<ActivityPage>(path('get_activity'), activityParams(f, cursor, PAGE));

export const useActivityPages = (filters: () => ActivityFilters) =>
	createInfiniteQuery(() => {
		const f = filters();
		return {
			queryKey: [...qk.activity, activityParams(f, null, PAGE)],
			queryFn: ({ pageParam }: { pageParam: string | null }) => activityPage(f, pageParam),
			initialPageParam: null as string | null,
			getNextPageParam: (last: ActivityPage) => last?.next ?? undefined,
			staleTime: 15_000,
			refetchInterval: 30_000
		};
	});

export const useRefreshActivity = () => {
	const qc = useQueryClient();
	return () => qc.invalidateQueries({ queryKey: qk.activity });
};

export const useWebhookNames = (enabled: () => boolean) =>
	createQuery(() => ({
		queryKey: qk.webhooks,
		queryFn: endpoints.webhooks,
		enabled: enabled(),
		staleTime: 60_000,
		select: (hooks: { id: string; name: string }[]) => new Map(hooks.map((h) => [h.id, h.name] as const))
	}));
