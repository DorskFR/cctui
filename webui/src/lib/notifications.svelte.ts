import type { Notification as Notice } from '@bindings/Notification';
import type { NotificationList } from '@bindings/NotificationList';
import type { NotificationTransition } from '@bindings/NotificationTransition';
import type { NotificationClearAll } from '@bindings/NotificationClearAll';
import type { NotificationActRequest } from '@bindings/NotificationActRequest';
import type { NotificationAction, NotificationData, NotificationTone } from '@dorsk/tsumikit';
import { ApiError, api } from './api';
import { path } from '@bindings/routes';
import { endpoints } from './queries/endpoints';
import { m } from '#lib/paraglide/messages.js';
import { accountHref, providerHref } from '#lib/components/organisms/accounts/account-page/account-nav.logic.ts';

const PAGE = 50;
const UNREAD = new Set(['pending', 'delivered']);
const TERMINAL = new Set(['resolved', 'expired']);

export const isUnread = (n: Notice) => UNREAD.has(n.state);
export const isTerminal = (n: Notice) => TERMINAL.has(n.state);

export interface NotificationApi {
	list(q: { state: 'open'; limit: number; before?: string }): Promise<NotificationList>;
	read(id: string): Promise<NotificationTransition>;
	act(id: string, body: NotificationActRequest): Promise<NotificationTransition>;
	dismiss(id: string, confirm?: boolean): Promise<NotificationTransition>;
	clearAll(confirm?: boolean): Promise<NotificationClearAll>;
}

const http: NotificationApi = {
	list: (q) => endpoints.notifications(q),
	read: (id) => endpoints.readNotification(id),
	act: (id, body) => endpoints.actNotification(id, body),
	dismiss: (id, confirm) => endpoints.dismissNotification(id, confirm),
	clearAll: (confirm) =>
		api.post<NotificationClearAll>(path('post_notifications_clear_all') + (confirm ? '?confirm=true' : ''))
};

function pageOf(raw: unknown): NotificationList {
	const p = (raw && typeof raw === 'object' ? raw : {}) as Partial<NotificationList>;
	return {
		notifications: Array.isArray(p.notifications) ? p.notifications : [],
		has_more: p.has_more === true,
		unread: typeof p.unread === 'number' ? p.unread : 0
	};
}

export interface NotificationSource {
	onNotification(cb: (n: Notice) => void): () => void;
	onNotificationsUnread(cb: (count: number) => void): () => void;
}

export type ActOutcome =
	| { kind: 'applied'; notification: Notice }
	| { kind: 'elsewhere'; notification: Notice }
	| { kind: 'failed'; error: unknown };

export type DismissOutcome = 'dismissed' | 'blocking' | 'refused' | 'failed';

type RawAction = { id?: unknown; label?: unknown; style?: unknown };

export function noticeActions(n: Notice): NotificationAction[] {
	if (!Array.isArray(n.actions)) return [];
	return (n.actions as RawAction[]).flatMap((a) => {
		if (typeof a?.id !== 'string') return [];
		const style = a.style === 'danger' || a.style === 'primary' ? a.style : undefined;
		return [
			{
				id: a.id,
				label: typeof a.label === 'string' ? a.label : a.id,
				variant: style,
				requiresConfirm: style === 'danger' || undefined
			}
		];
	});
}

function tone(severity: string): NotificationTone {
	if (severity === 'critical') return 'danger';
	if (severity === 'high') return 'warn';
	return 'info';
}

export function stateLabel(n: Notice): string | undefined {
	if (n.state !== 'acted' && !isTerminal(n)) return undefined;
	const decision = n.decision ?? n.state;
	return n.acted_channel
		? m.notif_state_on({ decision, channel: n.acted_channel })
		: m.notif_state({ decision });
}

export const DISPATCH_FAILED = 'dispatch_failed';
export const REDISPATCH = 'redispatch';

/** The failure record a dispatch notice stands for. */
export function failedDispatchOf(n: Notice): string | null {
	return n.kind === DISPATCH_FAILED && n.subject_kind === 'dispatch' && n.subject_id
		? n.subject_id
		: null;
}

export const failureHref = (record: string) =>
	`/dispatch-failures?record=${encodeURIComponent(record)}`;

/** The account and credential a limit reset notice names. */
function limitResetOf(n: Notice): [string, string] | null {
	if (n.subject_kind !== 'limit_reset' || !n.subject_id) return null;
	const [account, provider] = n.subject_id.split(':');
	return account && provider ? [account, provider] : null;
}

/** The account a signed-out notice names. */
function signedOutOf(n: Notice): string | null {
	if (n.subject_kind !== 'signed_out' || !n.subject_id) return null;
	return n.subject_id.split(':')[0] || null;
}

/** Where a notice opens: its session at the message that raised it, else its subject's page. */
export function noticeHref(n: Notice): string | undefined {
	if (n.session_id) {
		const q = new URLSearchParams({ session: n.session_id });
		if (n.anchor_seq != null) q.set('seq', String(n.anchor_seq));
		return `/sessions?${q}`;
	}
	const reset = limitResetOf(n);
	if (reset) return providerHref(reset[0], reset[1], 'resets');
	const signedOut = signedOutOf(n);
	if (signedOut) return accountHref(signedOut);
	const record = failedDispatchOf(n);
	return record ? failureHref(record) : undefined;
}

/** Answered here, not by the server: run the dispatch again. The row opens its record. */
function dispatchActions(n: Notice): NotificationAction[] {
	if (!failedDispatchOf(n)) return [];
	return [{ id: REDISPATCH, label: m.dispatch_failed_rerun() }];
}

/** Still waiting on a decision, read or not. */
export function needsAnswer(n: Notice): boolean {
	return !stateLabel(n) && noticeActions(n).length > 0;
}

function itemText(n: Notice, needs: boolean): string | undefined {
	if (!needs) return n.body ?? undefined;
	const lead = m.notifications_needs_answer();
	return n.body ? `${lead} · ${n.body}` : lead;
}

export function toItem(n: Notice): NotificationData {
	const state = stateLabel(n);
	const needs = needsAnswer(n);
	return {
		id: n.id,
		title: n.title,
		text: itemText(n, needs),
		time: n.created_at,
		icon: needs ? 'help' : undefined,
		tone: tone(n.severity),
		unread: isUnread(n),
		state,
		actions: state ? [] : [...noticeActions(n), ...dispatchActions(n)],
		href: noticeHref(n)
	};
}

const newestFirst = (a: Notice, b: Notice) =>
	b.created_at.localeCompare(a.created_at) || a.id.localeCompare(b.id);

export class NotificationStore {
	items = $state<Notice[]>([]);
	unread = $state(0);
	hasMore = $state(false);
	loading = $state(false);
	#api: NotificationApi;
	#reading = new Set<string>();

	constructor(api: NotificationApi = http) {
		this.#api = api;
	}

	upsert(n: Notice) {
		const rest = this.items.filter((x) => x.id !== n.id);
		this.items = isTerminal(n) ? rest : [...rest, n].sort(newestFirst);
	}

	setUnread(count: number) {
		this.unread = Math.max(0, count);
	}

	connect(source: NotificationSource): () => void {
		const offs = [
			source.onNotification((n) => this.upsert(n)),
			source.onNotificationsUnread((c) => this.setUnread(c))
		];
		return () => {
			for (const off of offs) off();
		};
	}

	async load() {
		this.loading = true;
		try {
			const page = pageOf(await this.#api.list({ state: 'open', limit: PAGE }));
			this.items = page.notifications.filter((n) => !isTerminal(n)).sort(newestFirst);
			this.hasMore = page.has_more;
			this.setUnread(page.unread);
		} finally {
			this.loading = false;
		}
	}

	async loadMore() {
		const last = this.items.at(-1);
		if (!last || this.loading) return;
		this.loading = true;
		try {
			const page = pageOf(await this.#api.list({ state: 'open', limit: PAGE, before: last.created_at }));
			for (const n of page.notifications) if (!this.items.some((x) => x.id === n.id)) this.upsert(n);
			this.hasMore = page.has_more;
			this.setUnread(page.unread);
		} finally {
			this.loading = false;
		}
	}

	/** Reading cancels a pending push escalation, so it must mean "seen". */
	async markRead(id: string) {
		const n = this.items.find((x) => x.id === id);
		if (!n || !isUnread(n) || this.#reading.has(id)) return;
		this.#reading.add(id);
		try {
			this.upsert((await this.#api.read(id)).notification);
		} catch {
			/* the next list load carries the real state */
		} finally {
			this.#reading.delete(id);
		}
	}

	async act(id: string, action: string): Promise<ActOutcome> {
		try {
			const t = await this.#api.act(id, { action, note: null, channel: 'web' });
			this.upsert(t.notification);
			return { kind: t.applied ? 'applied' : 'elsewhere', notification: t.notification };
		} catch (error) {
			return { kind: 'failed', error };
		}
	}

	/** `confirm` expires a notice a run still waits on, instead of refusing it. */
	async dismiss(id: string, confirm = false): Promise<DismissOutcome> {
		try {
			const t = await this.#api.dismiss(id, confirm);
			this.upsert(t.notification);
			return t.applied || isTerminal(t.notification) ? 'dismissed' : 'refused';
		} catch (e) {
			return e instanceof ApiError && e.status === 409 ? 'blocking' : 'failed';
		}
	}

	/** Without `confirm`, notices a run waits on stay listed and count as `kept`. */
	async clearAll(confirm = false): Promise<NotificationClearAll> {
		const done = await this.#api.clearAll(confirm);
		this.setUnread(done.unread);
		if (done.kept > 0) {
			await this.load();
		} else {
			this.items = [];
			this.hasMore = false;
		}
		return done;
	}
}

export const notifications = new NotificationStore();
