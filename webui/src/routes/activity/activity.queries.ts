import { createInfiniteQuery, createQuery } from '@tanstack/svelte-query';
import type { EventRecord } from '@bindings/EventRecord';
import type { Notification } from '@bindings/Notification';
import { endpoints } from '#lib/queries/endpoints.ts';
import { qk } from '#lib/queries/keys.ts';

export const PAGE = 50;

export interface Page<T> {
	rows: T[];
	hasMore: boolean;
}

const field = <T>(body: unknown, key: string): T[] => {
	const v = body && typeof body === 'object' ? (body as Record<string, unknown>)[key] : null;
	return Array.isArray(v) ? (v as T[]) : [];
};

const more = (body: unknown) =>
	!!body && typeof body === 'object' && (body as { has_more?: unknown }).has_more === true;

export async function eventPage(before: number | null): Promise<Page<EventRecord>> {
	const q: Record<string, string> = { limit: String(PAGE) };
	if (before !== null) q.before = String(before);
	const body: unknown = await endpoints.events(q);
	return { rows: field<EventRecord>(body, 'events'), hasMore: more(body) };
}

export async function notificationPage(before: string | null): Promise<Page<Notification>> {
	const body: unknown = await endpoints.notifications({
		state: 'all',
		limit: PAGE,
		...(before ? { before } : {})
	});
	return { rows: field<Notification>(body, 'notifications'), hasMore: more(body) };
}

export const useEventPages = (enabled: () => boolean) =>
	createInfiniteQuery(() => ({
		queryKey: qk.activityEvents,
		queryFn: ({ pageParam }: { pageParam: number | null }) => eventPage(pageParam),
		initialPageParam: null as number | null,
		getNextPageParam: (last: Page<EventRecord>) =>
			last.hasMore && last.rows.length ? last.rows[last.rows.length - 1].id : undefined,
		enabled: enabled(),
		staleTime: 30_000
	}));

export const useNotificationPages = (enabled: () => boolean) =>
	createInfiniteQuery(() => ({
		queryKey: qk.activityNotifications,
		queryFn: ({ pageParam }: { pageParam: string | null }) => notificationPage(pageParam),
		initialPageParam: null as string | null,
		getNextPageParam: (last: Page<Notification>) =>
			last.hasMore && last.rows.length ? last.rows[last.rows.length - 1].created_at : undefined,
		enabled: enabled(),
		staleTime: 30_000
	}));

export const useWebhookNames = (enabled: () => boolean) =>
	createQuery(() => ({
		queryKey: qk.webhooks,
		queryFn: endpoints.webhooks,
		enabled: enabled(),
		staleTime: 60_000,
		select: (hooks: { id: string; name: string }[]) => new Map(hooks.map((h) => [h.id, h.name] as const))
	}));
