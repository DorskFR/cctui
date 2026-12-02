<script lang="ts">
	import { tick } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { Button, Callout, Disclosure, EmptyState, LoadMore, Spinner, Text } from '@dorsk/tsumikit';
	import PageHead from '#lib/components/molecules/PageHead.svelte';
	import { errMessage } from '#lib/api.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { useCancelInboxEvent, useInboxEvents, useRetryInboxEvent } from '#lib/queries/inbox.ts';
	import {
		useDismissAllFailedDispatches,
		useDismissFailedDispatch,
		useFailedDispatchHistory,
		useRedispatch
	} from '#lib/queries/failedDispatches.ts';
	import { usePresets } from '#lib/queries/presets.ts';
	import { useSessions } from '#lib/queries/index.ts';
	import { displayNameOf } from '#lib/sessionName.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import ActivityFilterBar from './ActivityFilterBar.svelte';
	import ActivityDays from './ActivityDays.svelte';
	import {
		filtersToParams,
		fromDispatch,
		fromEvent,
		fromInbox,
		fromNotification,
		horizon,
		isFiltered,
		parseFilters,
		view,
		type ActivityEntry,
		type ActivityFilters,
		type ActivityKind,
		type Names,
		type RowAction
	} from './activity.logic';
	import { useEventPages, useNotificationPages, useWebhookNames } from './activity.queries';

	const filters = $derived(parseFilters(page.url.searchParams));
	const wants = (k: ActivityKind) => filters.kinds.length === 0 || filters.kinds.includes(k);
	const automation = $derived(hasFeature('automation'));

	const inbox = useInboxEvents(() => automation && wants('inbox'));
	const failures = useFailedDispatchHistory();
	const events = useEventPages(() => wants('event'));
	const notices = useNotificationPages(() => wants('notification'));
	const sessions = useSessions(() => false);
	const presets = usePresets();
	const webhooks = useWebhookNames(() => automation && wants('inbox'));

	const retryInbox = useRetryInboxEvent();
	const cancelInbox = useCancelInboxEvent();
	const redispatch = useRedispatch();
	const dismissDispatch = useDismissFailedDispatch();
	const dismissAllDispatches = useDismissAllFailedDispatches();
	let clearing = $state(false);

	const names = $derived<Names>({
		sessions: new Map((sessions.data?.sessions ?? []).map((s) => [s.id, displayNameOf(s)] as const).filter(([, n]) => n)),
		presets: new Map((presets.data ?? []).map((p) => [p.id, p.name] as const)),
		webhooks: webhooks.data ?? new Map()
	});
	const eventRows = $derived(events.data?.pages.flatMap((p) => p.rows) ?? []);
	const noticeRows = $derived(notices.data?.pages.flatMap((p) => p.rows) ?? []);

	const entries = $derived<ActivityEntry[]>([
		...(automation && wants('inbox') && Array.isArray(inbox.data) ? inbox.data.map((e) => fromInbox(e, names)) : []),
		...(wants('dispatch') && Array.isArray(failures.data) ? failures.data.map(fromDispatch) : []),
		...(wants('event') ? eventRows.map((ev) => fromEvent(ev, names)) : []),
		...(wants('notification') ? noticeRows.map((n) => fromNotification(n, names)) : [])
	]);
	const oldest = (times: string[]) => (times.length ? Math.min(...times.map(Date.parse)) : null);
	const cutoff = $derived(
		horizon([
			{
				oldest: oldest(eventRows.map((e) => e.occurred_at)),
				hasMore: wants('event') && !!events.hasNextPage
			},
			{
				oldest: oldest(noticeRows.map((n) => n.created_at)),
				hasMore: wants('notification') && !!notices.hasNextPage
			}
		])
	);
	const shown = $derived(view(entries, filters, cutoff));
	const counts = $derived.by(() => {
		const c: Record<string, number> = {};
		for (const e of entries) {
			c[e.kind] = (c[e.kind] ?? 0) + 1;
			c[e.state] = (c[e.state] ?? 0) + 1;
		}
		return c;
	});

	const loading = $derived(
		(automation && wants('inbox') && inbox.isPending) ||
			(wants('dispatch') && failures.isPending) ||
			(wants('event') && events.isPending) ||
			(wants('notification') && notices.isPending)
	);
	const errors = $derived(
		(
			[
				[m.activity_kind_inbox(), automation && wants('inbox') ? inbox.error : null],
				[m.activity_kind_dispatch(), wants('dispatch') ? failures.error : null],
				[m.activity_kind_event(), wants('event') ? events.error : null],
				[m.activity_kind_notification(), wants('notification') ? notices.error : null]
			] as [string, Error | null][]
		).filter((p): p is [string, Error] => p[1] !== null)
	);
	const canLoadMore = $derived(
		(wants('event') && !!events.hasNextPage) || (wants('notification') && !!notices.hasNextPage)
	);
	const fetchingMore = $derived(events.isFetchingNextPage || notices.isFetchingNextPage);

	const record = $derived(page.url.searchParams.get('record'));
	const focused = $derived(record ? `dispatch:${record}` : null);
	let restOpen = $state<boolean | null>(null);
	const restExpanded = $derived(restOpen ?? (shown.problemCount === 0 || isFiltered(filters)));

	$effect(() => {
		const key = focused;
		if (!key || !entries.some((e) => e.key === key)) return;
		void tick().then(() =>
			[...document.querySelectorAll<HTMLElement>('[data-key]')]
				.find((el) => el.dataset.key === key)
				?.scrollIntoView({ block: 'center' })
		);
	});

	function setFilters(next: ActivityFilters) {
		const params = filtersToParams(next, page.url.searchParams);
		const qs = params.toString();
		void goto(`${page.url.pathname}${qs ? `?${qs}` : ''}`, { replaceState: true });
	}

	async function loadMore() {
		await Promise.all([
			wants('event') && events.hasNextPage ? events.fetchNextPage() : null,
			wants('notification') && notices.hasNextPage ? notices.fetchNextPage() : null
		]);
	}

	const openDispatchFailures = $derived(
		wants('dispatch') ? entries.filter((e) => e.kind === 'dispatch' && e.state === 'failed').length : 0
	);

	async function dismissAll() {
		clearing = true;
		try {
			await dismissAllDispatches();
		} catch (e) {
			toasts.error(errMessage(e));
		} finally {
			clearing = false;
		}
	}

	async function act(entry: ActivityEntry, action: RowAction) {
		try {
			if (entry.kind === 'inbox') {
				await (action === 'retry' ? retryInbox : cancelInbox)(entry.id);
			} else if (entry.kind === 'dispatch' && action === 'retry') {
				await redispatch(entry.id);
				toasts.ok(m.activity_retried());
			} else if (entry.kind === 'dispatch' && action === 'dismiss') {
				await dismissDispatch(entry.id);
			}
		} catch (e) {
			toasts.error(errMessage(e));
		}
	}
</script>

<div class="page" data-journey="activity">
	<PageHead title={m.activity_title()} info={m.activity_info()}>
		{#if openDispatchFailures > 1}
			<Button disabled={clearing} onclick={dismissAll} data-journey="activity-dismiss-all">
				{m.dispatch_failed_dismiss_all()}
			</Button>
		{/if}
	</PageHead>
	<ActivityFilterBar {filters} {counts} onchange={setFilters} />

	{#each errors as [source, error] (source)}
		<Callout tone="warn">{m.activity_source_failed({ source, error: errMessage(error) })}</Callout>
	{/each}

	{#if loading && entries.length === 0}
		<div class="msg"><Spinner /></div>
	{:else if shown.problemCount === 0 && shown.restCount === 0 && !canLoadMore}
		<EmptyState
			icon="clock"
			size="compact"
			title={isFiltered(filters) ? m.activity_empty_filtered() : m.activity_empty()}
		/>
	{:else}
		{#if shown.problemCount > 0}
			<section class="section" data-journey="activity-problems">
				<h2 class="heading">
					<Text size="sm" weight="bold" tone="danger">{m.activity_problems({ count: shown.problemCount })}</Text>
				</h2>
				<ActivityDays groups={shown.problems} {focused} onaction={act} />
			</section>
		{/if}
		{#if shown.restCount > 0 || canLoadMore}
			{#if shown.problemCount > 0}
				<Disclosure open={restExpanded} onchange={(o) => (restOpen = o)} size="compact" chevron="start">
					{#snippet header()}
						<Text size="sm" weight="bold" tone="muted">{m.activity_everything_else({ count: shown.restCount })}</Text>
					{/snippet}
					{@render rest()}
				</Disclosure>
			{:else}
				{@render rest()}
			{/if}
		{/if}
	{/if}
</div>

{#snippet rest()}
	<section class="section" data-journey="activity-rest">
		<ActivityDays groups={shown.rest} {focused} onaction={act} />
		{#if canLoadMore}
			<LoadMore
				state={fetchingMore ? 'loading' : 'idle'}
				label={m.activity_load_more()}
				onload={() => void loadMore()}
				data-journey="activity-load-more"
			/>
		{/if}
	</section>
{/snippet}

<style>
	.page {
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
		min-width: 0;
	}
	.section {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		min-width: 0;
	}
	.heading {
		margin: 0;
		font-size: inherit;
	}
	.msg {
		display: grid;
		place-items: center;
		padding: var(--sp-6);
	}
</style>
