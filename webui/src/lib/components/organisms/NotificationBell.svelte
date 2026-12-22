<script lang="ts">
	import { goto } from '$app/navigation';
	import { Button, ConfirmModal, NotificationCenter, Switch } from '@dorsk/tsumikit';
	import { errMessage } from '#lib/api.ts';
	import {
		DETAILS,
		REDISPATCH,
		failedDispatchOf,
		failureHref,
		isUnread,
		notifications,
		stateLabel,
		toItem,
		type DismissOutcome,
		type NotificationStore
	} from '#lib/notifications.svelte.ts';
	import {
		waiting as waitingStore,
		waitingId,
		waitingRow,
		type WaitingStore
	} from '#lib/waiting.svelte.ts';
	import { notify } from '#lib/notify.svelte.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { failedDispatchEndpoints } from '#lib/queries/failedDispatches.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		store = notifications,
		waiting = waitingStore,
		open = $bindable(false),
		redispatch = failedDispatchEndpoints.redispatch
	}: {
		store?: NotificationStore;
		waiting?: WaitingStore;
		open?: boolean;
		redispatch?: (record: string) => Promise<unknown>;
	} = $props();

	type Tab = 'waiting' | 'news';

	/** Null until the user picks a tab: the panel then opens on what is due. */
	let picked = $state<Tab | null>(null);
	const tab = $derived<Tab>(picked ?? (waiting.count > 0 ? 'waiting' : 'news'));
	const listed = $derived(new Set(waiting.items.map((i) => i.ref_id)));
	/** An answer still due is listed under Waiting only. */
	const news = $derived(
		store.items.filter((n) => !listed.has(n.id) && !(n.subject_id && listed.has(n.subject_id)))
	);
	const items = $derived(tab === 'waiting' ? waiting.items.map(waitingRow) : news.map(toItem));
	const freshNews = $derived(news.filter(isUnread).length);
	const tabs = $derived([
		{ id: 'waiting', label: m.waiting_tab(), count: waiting.count || undefined },
		{ id: 'news', label: m.waiting_tab_news(), count: freshNews || undefined }
	]);

	function refresh() {
		void waiting.load().catch((e) => toasts.error(m.waiting_load_failed({ error: errMessage(e) })));
		store.load().catch((e) => toasts.error(m.notif_load_failed({ error: errMessage(e) })));
	}

	/** A hidden tab renders nothing anyone saw; reading would cancel the push. */
	function onvisible(id: string) {
		if (document.visibilityState === 'visible') void store.markRead(noticeOf(id) ?? id);
	}

	/** The notice that announced a waiting item. */
	function noticeOf(id: string): string | undefined {
		const ref = waiting.items.find((i) => waitingId(i) === id)?.ref_id;
		return ref && store.items.find((n) => n.id === ref || n.subject_id === ref)?.id;
	}

	async function answer(id: string, action: string) {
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

	async function onaction(id: string, action: string) {
		if (tab === 'waiting') return answer(id, action);
		const notice = store.items.find((n) => n.id === id);
		const failed = notice ? failedDispatchOf(notice) : null;
		if (failed && action === DETAILS) {
			open = false;
			return goto(failureHref(failed));
		}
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
		if (items.find((n) => n.id === id)?.href) open = false;
	}
</script>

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
	{items}
	{tabs}
	{tab}
	ontabchange={(id) => (picked = id as Tab)}
	unread={waiting.count}
	dot={freshNews > 0}
	dotLabel={m.waiting_bell_news()}
	loading={tab === 'waiting' ? waiting.loading && waiting.count === 0 : store.loading}
	hasMore={tab === 'news' && store.hasMore}
	bind:open
	title={m.notif_center_title()}
	markAll={false}
	headerAction={tab === 'news'
		? {
				icon: 'trash',
				label: m.notif_clear_all(),
				disabled: store.items.length === 0,
				onclick: () => void clearAll()
			}
		: undefined}
	closeLabel={m.notif_center_close()}
	emptyTitle={tab === 'waiting' ? m.waiting_empty_title() : m.notif_center_empty_title()}
	emptyDescription={tab === 'waiting'
		? m.waiting_empty_description()
		: m.notif_center_empty_description()}
	placement="bottom-end"
	onopenchange={(o) => {
		if (o) refresh();
		else picked = null;
	}}
	{onaction}
	onread={(id) => void store.markRead(id)}
	onloadmore={() => void store.loadMore().catch(() => {})}
	{onvisible}
	{onitemopen}
	ondismiss={tab === 'news' ? ondismiss : undefined}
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
