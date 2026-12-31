import type { IconName, NotificationAction, NotificationData } from '@dorsk/tsumikit';
import type { UserActionAnswered } from '@bindings/UserActionAnswered';
import type { UserActionStatus } from '@bindings/UserActionStatus';
import type { WaitingItem } from '@bindings/WaitingItem';
import type { WaitingKind } from '@bindings/WaitingKind';
import type { WaitingList } from '@bindings/WaitingList';
import { api } from './api';
import { path } from '@bindings/routes';
import { endpoints } from './queries/endpoints';
import { fontScale } from '#lib/fontscale.svelte.ts';
import { m } from '#lib/paraglide/messages.js';

const DEBOUNCE_MS = 300;
/** Context proposals raise no live frame. */
const POLL_MS = 60_000;
/** An answer is out this long before a prompt that is still open counts as
 *  not delivered. */
const DELIVERY_MS = 6000;

export interface WaitingApi {
	list(): Promise<WaitingList>;
	/** False when the answer could not be sent. */
	permission(session: string, request: string, allow: boolean, option?: string): boolean;
	tick(session: string, action: string, status: UserActionStatus): Promise<unknown>;
	pick(session: string, action: string, option: number): Promise<Pick<UserActionAnswered, 'applied' | 'sent'>>;
	approve(notification: string, action: string): Promise<unknown>;
}

export interface WaitingSource {
	onWaitingChanged(cb: () => void): () => void;
	respondPermission(session: string, request: string, allow: boolean, option?: string): void;
	readonly status: string;
}

/** Names one asking: a prompt raised again under the same request id is another. */
export const waitingId = (i: WaitingItem) =>
	`${i.kind}:${i.session_id ?? ''}:${i.ref_id}:${i.created_at}`;

const KIND_LABEL: Record<WaitingKind, () => string> = {
	permission: m.waiting_kind_permission,
	trust: m.waiting_kind_trust,
	question: m.waiting_kind_question,
	plan: m.waiting_kind_plan,
	user_action: m.waiting_kind_user_action,
	approval: m.waiting_kind_approval,
	held_message: m.waiting_kind_held_message,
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
	held_message: 'clock',
	context: 'book',
	link_message: 'link'
};

/** Fits the row's one line of text beside its actions on the narrowest phone at
 *  normal text size, so nothing is cut next to a link that approves. */
const FITS = 26;

/** Rough width in narrow letters: capitals are wider, CJK and emoji double. */
function widthOf(text: string): number {
	let w = 0;
	for (const c of text) w += /[ -~]/.test(c) ? (/[A-Z@%mw]/.test(c) ? 1.6 : 1) : 2;
	return w;
}

const fits = (i: WaitingItem) =>
	!i.detail?.includes('\n') && widthOf(asked(i)) * Math.max(1, fontScale.current) <= FITS;

const asked = (i: WaitingItem) =>
	i.kind === 'permission'
		? [i.title, i.detail].filter(Boolean).join(': ')
		: [i.title, i.detail].filter(Boolean).join(' · ');

const allows = (kind: string) => kind.startsWith('allow');
/** The plain yes and the no are the two buttons; standing choices follow. */
const rank = (kind: string) => (kind === 'allow_once' ? 0 : kind === 'reject_once' ? 1 : 2);

/** Two choices are the row's buttons when the whole question fits it. A longer
 *  one, more choices or several at once are answered on the card, where all of it
 *  can be read. */
function picksOf(i: WaitingItem): NotificationAction[] {
	const options = i.options ?? [];
	if (options.length > 2 || options.some((o) => o.kind !== 'pick') || !fits(i)) return [];
	return options.map((o) => ({ id: `pick:${o.option_id}`, label: o.name }));
}

/** Answers given in the list itself. A text that was cut, or an answer that
 *  needs more than a click, is decided where it can be read whole. */
export function waitingActions(i: WaitingItem): NotificationAction[] {
	if (i.cut) return [];
	switch (i.kind) {
		case 'permission':
			if (!i.detail || !fits(i)) return [];
			if (i.options?.length) {
				return [...i.options].sort((a, b) => rank(a.kind) - rank(b.kind)).map((o) => ({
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
			if (i.options?.length) return picksOf(i);
			return [
				{ id: 'done', label: m.waiting_done(), variant: 'primary' },
				{ id: 'dropped', label: m.waiting_drop() }
			];
		case 'approval':
			if (!fits(i)) return [];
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
	if (!i.session_id) return '/sessions';
	return `/sessions?${new URLSearchParams({ session: i.session_id })}`;
}

/** `state` is set once the item is settled: the row then stays, without buttons. */
export function waitingRow(i: WaitingItem, state?: string, unread = false): NotificationData {
	return {
		id: waitingId(i),
		title: [KIND_LABEL[i.kind]?.() ?? i.kind, i.session_label, i.archived && m.sessions_status_archived()]
			.filter(Boolean)
			.join(' · '),
		text: asked(i) || undefined,
		time: i.created_at,
		icon: KIND_ICON[i.kind] ?? 'help',
		tone: i.blocking ? 'warn' : 'info',
		unread: unread && !state,
		group: m.waiting_group(),
		fixed: true,
		state,
		actions: state ? [] : waitingActions(i),
		href: waitingHref(i)
	};
}

/** Messages held for a session whose cache has expired, oldest first. Its card
 *  offers the three choices; the list row only leads there. */
export function heldFor(items: WaitingItem[], sessionId: string): WaitingItem[] {
	return items
		.filter((i) => i.kind === 'held_message' && i.session_id === sessionId)
		.sort((a, b) => a.created_at.localeCompare(b.created_at));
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
	#recheck: ReturnType<typeof setTimeout> | undefined;
	#asked = 0;
	#sent = new Map<string, number>();
	/** An answer did not reach the agent, and its item is back. */
	onundelivered: (() => void) | null = null;
	/** An item was answered before, elsewhere, or its session is over and gets no message. */
	onunsent: ((id: string, why: 'elsewhere' | 'over') => void) | null = null;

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
			if (asked === this.#asked) this.items = this.#withoutSent(items);
		} finally {
			if (asked === this.#asked) this.loading = false;
		}
	}

	#withoutSent(items: WaitingItem[]): WaitingItem[] {
		const now = Date.now();
		const open = new Set(items.map(waitingId));
		let back = false;
		for (const [id, at] of this.#sent) {
			if (!open.has(id)) this.#sent.delete(id);
			else if (now - at >= DELIVERY_MS) {
				this.#sent.delete(id);
				back = true;
			}
		}
		if (back) this.onundelivered?.();
		if (this.#sent.size) {
			clearTimeout(this.#recheck);
			this.#recheck = setTimeout(() => this.refreshSoon(), DELIVERY_MS);
		}
		return items.filter((i) => !this.#sent.has(waitingId(i)));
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
			clearTimeout(this.#recheck);
		};
	}

	/** Answer one item; it leaves the list once the answer was sent. False keeps
	 *  it, as nothing was sent. */
	async answer(id: string, action: string): Promise<boolean> {
		const item = this.items.find((i) => waitingId(i) === id);
		if (!item || this.#sent.has(id)) return true;
		this.#sent.set(id, Date.now());
		let sent = false;
		try {
			sent = await this.#send(item, action);
		} finally {
			if (!sent) this.#sent.delete(id);
		}
		if (!sent) return false;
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
			const picked = i.options?.find((o) => `pick:${o.option_id}` === action);
			if (picked) {
				const { applied, sent } = await this.#api.pick(i.session_id, i.ref_id, Number(picked.option_id));
				if (!applied || !sent) this.onunsent?.(waitingId(i), applied ? 'over' : 'elsewhere');
			} else await this.#api.tick(i.session_id, i.ref_id, action as UserActionStatus);
			return true;
		}
		if (i.kind === 'approval' || i.kind === 'held_message') {
			await this.#api.approve(i.ref_id, action);
			return true;
		}
		return false;
	}
}

export interface SeenRow {
	item: WaitingItem;
	/** Set once the item left the list. */
	state?: string;
}

/** The open panel's rows: what arrives goes on top, and a row that was answered
 *  stays in its place and says so. */
export function followRows(
	seen: SeenRow[],
	items: WaitingItem[],
	stateOf: (id: string) => string
): SeenRow[] {
	const open = new Map(items.map((i) => [waitingId(i), i]));
	const rows = seen.map((r) => {
		const id = waitingId(r.item);
		const now = open.get(id);
		open.delete(id);
		return now ? { item: now } : { item: r.item, state: r.state ?? stateOf(id) };
	});
	return [...[...open.values()].map((item) => ({ item })), ...rows];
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
	pick: (session, action, option) => endpoints.answerUserAction(session, action, { picks: [option] }),
	approve: (id, action) => endpoints.actNotification(id, { action, note: null, channel: 'web' })
});

export function connectWaiting(source: WaitingSource): () => void {
	socket = source;
	return waiting.connect(source);
}
