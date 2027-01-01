<script lang="ts">
	import { tick, untrack } from 'svelte';
	import { Button, ConfirmModal, NotificationCenter, Switch, type NotificationData } from '@dorsk/tsumikit';
	import { errMessage } from '#lib/api.ts';
	import {
		REDISPATCH,
		failedDispatchOf,
		isUnread,
		notifications,
		stateLabel,
		toItem,
		type DismissOutcome,
		type NotificationStore
	} from '#lib/notifications.svelte.ts';
	import {
		waiting as waitingStore,
		followRows,
		waitingId,
		waitingRow,
		type SeenRow,
		type WaitingStore
	} from '#lib/waiting.svelte.ts';
	import { notify } from '#lib/notify.svelte.ts';
	import { pendingSpawns, type PendingSpawn } from '#lib/pendingSpawns.svelte.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { failedDispatchEndpoints } from '#lib/queries/failedDispatches.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import type { JobsEntry } from './WorkJobs.svelte';

	const JOBS = 'work-jobs';

	let {
		jobs = null,
		store = notifications,
		waiting = waitingStore,
		open = $bindable(false),
		redispatch = failedDispatchEndpoints.redispatch,
		settleMs = 600
	}: {
		/** Stopped work jobs: one entry and one count for all of them. */
		jobs?: JobsEntry | null;
		store?: NotificationStore;
		waiting?: WaitingStore;
		open?: boolean;
		redispatch?: (record: string) => Promise<unknown>;
		/** How long presses are ignored after rows moved. */
		settleMs?: number;
	} = $props();

	let rows = $state.raw<SeenRow[]>([]);
	let answers = new Map<string, string>();
	/** When rows last moved: a press aimed before that lands on another row. */
	let movedAt = 0;

	const ROW = '[data-tsu="NotificationItem"]';
	const tops = () =>
		new Map(
			[...document.querySelectorAll<HTMLElement>(`${ROW}[data-id]`)].map((el) => [
				el.dataset.id,
				el.getBoundingClientRect().top
			])
		);

	$effect(() => {
		const items = waiting.items;
		if (!open) return;
		untrack(() => {
			const next = followRows(
				rows,
				items,
				(id) => answers.get(id) ?? m.waiting_settled()
			);
			const changed = next.some(
				(r, n) =>
					rows[n] &&
					(!r.state !== !rows[n].state || waitingId(r.item) !== waitingId(rows[n].item))
			);
			const before = tops();
			rows = next;
			if (changed) movedAt = performance.now();
			void tick().then(() => {
				const after = tops();
				for (const [id, top] of before) {
					if (Math.abs((after.get(id) ?? top) - top) > 2) movedAt = performance.now();
				}
			});
		});
	});

	function onopenchange(isOpen: boolean) {
		if (!isOpen) {
			rows = [];
			answers.clear();
			return;
		}
		refresh();
	}

	/** A press meant for what was there before must neither answer nor open the
	 *  row that is there now, and nothing is approved while its text is cut. */
	function guardPress(e: MouseEvent) {
		if (!open) return;
		const target = e.target as Element;
		const row = target.closest?.(ROW);
		if (!row) return;
		const early = performance.now() - movedAt < settleMs;
		const action = target.closest<HTMLElement>('[data-action]')?.dataset.action ?? '';
		const text = row.querySelector('p');
		const unread =
			/^(allow|approve|option:)/.test(action) &&
			!!text &&
			(text.scrollHeight > text.clientHeight + 1 || text.scrollWidth > text.clientWidth + 1);
		if (!early && !unread) return;
		e.preventDefault();
		e.stopPropagation();
		if (!early) toasts.info(m.waiting_read_first());
	}

	const listed = $derived(new Set(waiting.items.map((i) => i.ref_id)));
	/** An answer still due is listed once, on top. A prompt that is not there has
	 *  its machine away: nobody can answer it, so it is no news either. */
	const news = $derived(
		store.items.filter(
			(n) =>
				n.kind !== 'needs_input' &&
				!listed.has(n.id) &&
				!(n.subject_id && listed.has(n.subject_id)) &&
				!jobs?.records.includes(failedDispatchOf(n) ?? '')
		)
	);
	const jobsRow = (j: JobsEntry): NotificationData => ({
		id: JOBS,
		title: j.title,
		time: j.time,
		icon: 'alert-circle',
		tone: j.counts ? 'warn' : 'neutral',
		fixed: true,
		actions: [{ id: JOBS, label: m.common_open() }]
	});
	/** A session that did not start has no row: it is said here. */
	const START = 'start:';
	const startRow = (p: PendingSpawn): NotificationData => ({
		id: START + p.commandId,
		title: m.bell_start_failed({ name: p.name.trim() || p.workingDir }),
		text: p.failure ?? undefined,
		time: new Date(p.since).toISOString(),
		icon: 'alert',
		tone: 'danger',
		unread: true
	});
	function openJobs() {
		open = false;
		jobs?.open();
	}
	const items = $derived([
		...rows.map((r) => waitingRow(r.item, r.state, noticeIsUnread(r.item.ref_id))),
		...pendingSpawns.failed.map(startRow),
		...(jobs ? [jobsRow(jobs)] : []),
		...news.map(toItem)
	]);
	const freshNews = $derived(news.filter(isUnread).length);

	function refresh() {
		void waiting.load().catch((e) => toasts.error(m.waiting_load_failed({ error: errMessage(e) })));
		store.load().catch((e) => toasts.error(m.notif_load_failed({ error: errMessage(e) })));
	}

	function read(id: string) {
		if (id !== JOBS && !id.startsWith(START)) void store.markRead(noticeOf(id) ?? id);
	}

	/** A hidden tab renders nothing anyone saw; reading would cancel the push. */
	function onvisible(id: string) {
		if (document.visibilityState === 'visible') read(id);
	}

	/** The notice that announced a waiting item. */
	const noticeFor = (ref: string) =>
		store.items.find((n) => n.id === ref || n.subject_id === ref);
	function noticeIsUnread(ref: string): boolean {
		const n = noticeFor(ref);
		return !!n && isUnread(n);
	}
	function noticeOf(id: string): string | undefined {
		const ref = rows.find((r) => waitingId(r.item) === id)?.item.ref_id;
		return ref && noticeFor(ref)?.id;
	}

	async function answer(id: string, action: string) {
		const label = items.find((i) => i.id === id)?.actions?.find((a) => a.id === action)?.label;
		if (label) answers.set(id, m.waiting_answered({ answer: label }));
		try {
			if (!(await waiting.answer(id, action))) toasts.error(m.waiting_not_sent());
		} catch (e) {
			toasts.error(m.notif_act_failed({ error: errMessage(e) }));
			waiting.refreshSoon();
		}
	}

	async function rerun(record: string) {
		try {
			await redispatch(record);
			toasts.ok(m.notif_redispatched());
		} catch (e) {
			toasts.error(m.notif_act_failed({ error: errMessage(e) }));
		}
	}

	$effect(() => {
		waiting.onundelivered = () => toasts.error(m.waiting_not_delivered());
		waiting.onunsent = (id, why) => {
			if (why === 'over') return void toasts.info(m.user_actions_kept());
			answers.set(id, m.waiting_settled());
			toasts.info(m.user_actions_already_answered());
		};
		return () => (waiting.onundelivered = waiting.onunsent = null);
	});

	async function onaction(id: string, action: string) {
		if (id === JOBS) return openJobs();
		if (rows.some((r) => waitingId(r.item) === id)) return answer(id, action);
		const notice = store.items.find((n) => n.id === id);
		const failed = notice ? failedDispatchOf(notice) : null;
		if (failed && action === REDISPATCH) return rerun(failed);
		const out = await store.act(id, action);
		if (out.kind === 'elsewhere') {
			const state = stateLabel(out.notification) ?? out.notification.state;
			toasts.info(m.notif_answered_elsewhere({ state }));
		} else if (out.kind === 'failed') {
			toasts.error(m.notif_act_failed({ error: errMessage(out.error) }));
		}
	}

	let blockingId = $state<string | null>(null);
	let confirmingBlocking = $state(false);

	function dismissed(id: string, out: DismissOutcome) {
		if (out === 'refused') {
			const n = store.items.find((x) => x.id === id);
			const state = (n && stateLabel(n)) ?? n?.state ?? '';
			toasts.error(m.notif_clear_dismiss_refused({ state }));
		} else if (out !== 'dismissed') {
			toasts.error(m.notif_dismiss_failed());
		}
	}

	async function ondismiss(id: string) {
		if (id.startsWith(START)) return pendingSpawns.dismiss(id.slice(START.length));
		const out = await store.dismiss(id);
		if (out === 'blocking') {
			blockingId = id;
			confirmingBlocking = true;
			return;
		}
		dismissed(id, out);
	}

	async function dismissBlocking() {
		const id = blockingId;
		if (!id) return;
		dismissed(id, await store.dismiss(id, true));
	}

	let awaited = $state(0);
	let confirmingClear = $state(false);

	async function clearAll(confirm = false) {
		for (const p of pendingSpawns.failed) pendingSpawns.dismiss(p.commandId);
		if (news.length === 0) return;
		try {
			const done = await store.clearAll(confirm);
			if (done.kept === 0) return;
			awaited = done.kept;
			if (confirm) toasts.info(m.notif_clear_kept({ count: done.kept }));
			else confirmingClear = true;
		} catch (e) {
			toasts.error(m.notif_clear_failed({ error: errMessage(e) }));
		}
	}

	async function toggleNotify() {
		if (settings.notifyEnabled) {
			await settings.setNotifyEnabled(false);
			toasts.info(m.nav_notify_off());
			return;
		}
		if (!notify.supported) {
			toasts.error(m.nav_notify_unsupported());
			return;
		}
		const ok = await settings.setNotifyEnabled(true);
		if (ok) toasts.ok(m.nav_notify_on());
		else toasts.error(m.nav_notify_blocked());
	}

	function onitemopen(id: string) {
		if (id === JOBS) return openJobs();
		if (items.find((n) => n.id === id)?.href) open = false;
	}
</script>

<svelte:document onclickcapture={guardPress} />

{#snippet footer()}
	<Switch
		size="sm"
		label={m.notif_desktop_toggle()}
		labelVisible
		checked={settings.notifyEnabled}
		onclick={(e) => {
			e.preventDefault();
			void toggleNotify();
		}}
	/>
	<Button variant="link" size="sm" href="/activity?kind=notification" onclick={() => (open = false)}>
		{m.composer_voice_notif_history()}
	</Button>
{/snippet}

<NotificationCenter
	compact
	{items}
	unread={waiting.count + pendingSpawns.failed.length + (jobs?.counts ? 1 : 0)}
	dot={freshNews > 0}
	dotLabel={m.waiting_bell_news()}
	loading={store.loading || (waiting.loading && waiting.count === 0)}
	hasMore={store.hasMore}
	bind:open
	title={m.notif_center_title()}
	markAll={false}
	headerAction={{
		icon: 'trash',
		label: m.notif_clear_all(),
		disabled: news.length + pendingSpawns.failed.length === 0,
		onclick: () => void clearAll()
	}}
	closeLabel={m.notif_center_close()}
	emptyTitle={m.notif_center_empty_title()}
	emptyDescription={m.notif_center_empty_description()}
	placement="bottom-end"
	{onopenchange}
	{onaction}
	onread={read}
	onloadmore={() => void store.loadMore().catch(() => {})}
	{onvisible}
	{onitemopen}
	{ondismiss}
	{footer}
/>

<ConfirmModal
	bind:open={confirmingBlocking}
	tone="danger"
	title={m.notif_dismiss_blocking_title()}
	message={m.notif_dismiss_blocking()}
	confirmLabel={m.notif_dismiss_anyway()}
	cancelLabel={m.common_cancel()}
	onconfirm={dismissBlocking}
/>

<ConfirmModal
	bind:open={confirmingClear}
	tone="danger"
	title={m.notif_clear_blocking_title()}
	message={m.notif_clear_blocking({ count: awaited })}
	confirmLabel={m.notif_clear_anyway()}
	cancelLabel={m.common_cancel()}
	onconfirm={() => clearAll(true)}
	oncancel={() => toasts.info(m.notif_clear_kept({ count: awaited }))}
/>
