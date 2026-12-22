import type { IconName, NotificationAction, NotificationData } from '@dorsk/tsumikit';
import type { UserActionStatus } from '@bindings/UserActionStatus';
import type { WaitingItem } from '@bindings/WaitingItem';
import type { WaitingKind } from '@bindings/WaitingKind';
import type { WaitingList } from '@bindings/WaitingList';
import { api } from './api';
import { path } from '@bindings/routes';
import { endpoints } from './queries/endpoints';
import { m } from '#lib/paraglide/messages.js';

const DEBOUNCE_MS = 300;
/** Context proposals raise no live frame. */
const POLL_MS = 60_000;

export interface WaitingApi {
	list(): Promise<WaitingList>;
	/** False when the answer could not be sent. */
	permission(session: string, request: string, allow: boolean, option?: string): boolean;
	tick(session: string, action: string, status: UserActionStatus): Promise<unknown>;
	approve(notification: string, action: string): Promise<unknown>;
}

export interface WaitingSource {
	onWaitingChanged(cb: () => void): () => void;
	respondPermission(session: string, request: string, allow: boolean, option?: string): void;
	readonly status: string;
}

export const waitingId = (i: WaitingItem) => `${i.kind}:${i.session_id ?? ''}:${i.ref_id}`;

const KIND_LABEL: Record<WaitingKind, () => string> = {
	permission: m.waiting_kind_permission,
	trust: m.waiting_kind_trust,
	question: m.waiting_kind_question,
	plan: m.waiting_kind_plan,
	user_action: m.waiting_kind_user_action,
	approval: m.waiting_kind_approval,
	context: m.waiting_kind_context,
	link_message: m.waiting_kind_link_message
};

const KIND_ICON: Record<WaitingKind, IconName> = {
	permission: 'lock',
	trust: 'folder',
	question: 'help',
	plan: 'map',
	user_action: 'user',
	approval: 'check-circle',
	context: 'book',
	link_message: 'link'
};

/** Fits the row's two lines on the narrowest phone, so nothing hides behind
 *  "Show more" next to an Allow button. */
const SHOWN_WHOLE = 64;

const asked = (i: WaitingItem) =>
	i.kind === 'permission'
		? [i.title, i.detail].filter(Boolean).join(': ')
		: [i.title, i.detail].filter(Boolean).join(' · ');

const allows = (kind: string) => kind.startsWith('allow');

/** Answers given in the list itself. A text that was cut, or an answer that
 *  needs more than a click, is decided where it can be read whole. */
export function waitingActions(i: WaitingItem): NotificationAction[] {
	if (i.cut) return [];
	switch (i.kind) {
		case 'permission':
			if (!i.detail || i.detail.includes('\n') || asked(i).length > SHOWN_WHOLE) return [];
			if (i.options?.length) {
				return i.options.map((o) => ({
					id: `option:${o.option_id}`,
					label: o.name || o.kind,
					variant: o.kind === 'allow_once' ? 'primary' : undefined
				}));
			}
			return [
				{ id: 'allow', label: m.permission_allow(), variant: 'primary' },
				{ id: 'deny', label: m.permission_deny() }
			];
		case 'user_action':
			return [
				{ id: 'done', label: m.waiting_done(), variant: 'primary' },
				{ id: 'dropped', label: m.waiting_drop() }
			];
		case 'approval':
			return [
				{ id: 'approve', label: m.waiting_approve(), variant: 'primary' },
				{ id: 'reject', label: m.waiting_reject() }
			];
		default:
			return [];
	}
}

export function waitingHref(i: WaitingItem): string {
	if (i.kind === 'context') return `/context?review=${encodeURIComponent(i.ref_id)}`;
	if (!i.session_id) return '/cctuiverse';
	return `/sessions?${new URLSearchParams({ session: i.session_id })}`;
}

export function waitingRow(i: WaitingItem): NotificationData {
	return {
		id: waitingId(i),
		title: [KIND_LABEL[i.kind]?.() ?? i.kind, i.session_label].filter(Boolean).join(' · '),
		text: asked(i) || undefined,
		time: i.created_at,
		icon: KIND_ICON[i.kind] ?? 'help',
		tone: i.blocking ? 'warn' : 'info',
		actions: waitingActions(i),
		href: waitingHref(i)
	};
}

function itemsOf(raw: unknown): WaitingItem[] {
	const items = (raw as Partial<WaitingList> | null)?.items;
	return Array.isArray(items) ? items : [];
}

const newestFirst = (a: WaitingItem, b: WaitingItem) => b.created_at.localeCompare(a.created_at);

/** Everything that waits for the user, across sessions. */
export class WaitingStore {
	items = $state.raw<WaitingItem[]>([]);
	loading = $state(false);
	#api: WaitingApi;
	#timer: ReturnType<typeof setTimeout> | undefined;
	#asked = 0;

	constructor(api: WaitingApi) {
		this.#api = api;
	}

	get count(): number {
		return this.items.length;
	}

	async load() {
		const asked = ++this.#asked;
		this.loading = true;
		try {
			const items = itemsOf(await this.#api.list()).sort(newestFirst);
			if (asked === this.#asked) this.items = items;
		} finally {
			if (asked === this.#asked) this.loading = false;
		}
	}

	/** A burst of changes becomes one request. */
	refreshSoon() {
		clearTimeout(this.#timer);
		this.#timer = setTimeout(() => void this.load().catch(() => {}), DEBOUNCE_MS);
	}

	connect(source: Pick<WaitingSource, 'onWaitingChanged'>): () => void {
		const off = source.onWaitingChanged(() => this.refreshSoon());
		const poll = setInterval(() => {
			if (document.visibilityState === 'visible') this.refreshSoon();
		}, POLL_MS);
		return () => {
			off();
			clearInterval(poll);
			clearTimeout(this.#timer);
		};
	}

	/** Answer one item; it leaves the list once the answer was sent. False keeps
	 *  it, as nothing was sent. */
	async answer(id: string, action: string): Promise<boolean> {
		const item = this.items.find((i) => waitingId(i) === id);
		if (!item) return true;
		if (!(await this.#send(item, action))) return false;
		this.items = this.items.filter((i) => waitingId(i) !== id);
		this.refreshSoon();
		return true;
	}

	async #send(i: WaitingItem, action: string): Promise<boolean> {
		if (i.kind === 'permission') {
			if (!i.session_id) return false;
			const option = i.options?.find((o) => `option:${o.option_id}` === action);
			const allow = option ? allows(option.kind) : action === 'allow';
			return this.#api.permission(i.session_id, i.ref_id, allow, option?.option_id);
		}
		if (i.kind === 'user_action' && i.session_id) {
			await this.#api.tick(i.session_id, i.ref_id, action as UserActionStatus);
			return true;
		}
		if (i.kind === 'approval') {
			await this.#api.approve(i.ref_id, action);
			return true;
		}
		return false;
	}
}

let socket: WaitingSource | null = null;

export const waiting = new WaitingStore({
	list: () => api.get<WaitingList>(path('get_waiting')),
	permission: (session, request, allow, option) => {
		if (socket?.status !== 'open') return false;
		socket.respondPermission(session, request, allow, option);
		return true;
	},
	tick: (session, action, status) => endpoints.tickUserAction(session, action, status),
	approve: (id, action) => endpoints.actNotification(id, { action, note: null, channel: 'web' })
});

export function connectWaiting(source: WaitingSource): () => void {
	socket = source;
	return waiting.connect(source);
}
