import type { ActivityItem } from '@bindings/ActivityItem';
import type { EventRecord } from '@bindings/EventRecord';
import type { FailedDispatch } from '@bindings/FailedDispatch';
import type { Notification } from '@bindings/Notification';
import type { InboxEvent } from '#lib/queries/inbox.ts';
import { actorKind, sessionHref as eventSessionHref, subjectOf, type ActorKind } from '#lib/events.ts';
import { m } from '#lib/paraglide/messages.js';
import { noticeHref } from '#lib/notifications.svelte.ts';
import { sessionHref } from '#lib/sessionFailureToast.ts';

export const KINDS = ['inbox', 'dispatch', 'event', 'notification'] as const;
export const STATES = ['failed', 'pending', 'ok', 'cancelled'] as const;
export type ActivityKind = (typeof KINDS)[number];
export type ActivityState = (typeof STATES)[number];
export type RowAction = 'retry' | 'dismiss' | 'cancel';

export interface ActivityEntry {
	key: string;
	kind: ActivityKind;
	id: string;
	at: number;
	state: ActivityState;
	outcome: string;
	source: string;
	sourceId: string | null;
	summary: string;
	detail: string | null;
	href: string | null;
	retry: boolean;
	dismiss: boolean;
	cancel: boolean;
	dispatch?: FailedDispatch;
}

export interface Names {
	sessions: ReadonlyMap<string, string>;
	presets: ReadonlyMap<string, string>;
	webhooks: ReadonlyMap<string, string>;
}

export const NO_NAMES: Names = { sessions: new Map(), presets: new Map(), webhooks: new Map() };

const base = { detail: null, href: null, retry: false, dismiss: false, cancel: false };

function laneName(laneKey: string, names: Names): { name: string | null; session: string | null } {
	const [prefix, id = '', topic] = laneKey.split(':');
	if (prefix === 'session') return { name: names.sessions.get(id) ?? null, session: id };
	const name = prefix === 'preset' ? names.presets.get(id) : undefined;
	if (!name) return { name: null, session: null };
	return { name: topic && topic !== 'default' ? `${name} · ${topic}` : name, session: null };
}

function hookId(e: InboxEvent): string | null {
	const fromPayload = e.payload?.hook_id;
	if (typeof fromPayload === 'string') return fromPayload;
	return e.source_id?.split(':')[0] || null;
}

function inboxSource(e: InboxEvent, names: Names): { source: string; session: string | null } {
	const lane = laneName(e.lane_key, names);
	const id = e.source === 'webhook' ? hookId(e) : null;
	const origin = id ? names.webhooks.get(id) : undefined;
	const source = [origin, lane.name].filter(Boolean).join(' → ');
	return { source: source || e.source, session: lane.session };
}

export function fromInbox(e: InboxEvent, names: Names = NO_NAMES): ActivityEntry {
	const { source, session } = inboxSource(e, names);
	const unconfirmed = e.status === 'delivered' && e.delivery_verdict === 'unconfirmed';
	const state: ActivityState =
		e.status === 'dead'
			? 'failed'
			: unconfirmed
				? 'pending'
				: e.status === 'delivered'
					? 'ok'
					: e.status === 'cancelled'
						? 'cancelled'
						: 'pending';
	const landed = e.delivered_session_id ?? session;
	const outcome = [e.status, e.delivered_as, unconfirmed ? 'unconfirmed' : null].filter(Boolean).join(' · ');
	return {
		...base,
		key: `inbox:${e.id}`,
		kind: 'inbox',
		id: e.id,
		at: Date.parse(e.created_at),
		state,
		outcome,
		source,
		sourceId: [e.lane_key, e.source_id].filter(Boolean).join('\n'),
		summary: e.body,
		detail: e.last_error,
		href: landed ? sessionHref(landed) : null,
		retry: state === 'failed',
		dismiss: state === 'failed',
		cancel: state === 'pending' && !unconfirmed
	};
}

export function fromDispatch(d: FailedDispatch): ActivityEntry {
	const state: ActivityState = d.dismissed ? 'cancelled' : d.superseded_by ? 'ok' : 'failed';
	const prompt = d.prompt_head?.split('\n').find((l) => l.trim())?.trim();
	return {
		...base,
		key: `dispatch:${d.session_id}`,
		kind: 'dispatch',
		id: d.session_id,
		at: Date.parse(d.dispatched_at),
		state,
		outcome: d.superseded_by ? 'rerun' : d.reason,
		source: d.name?.trim() || d.repo || d.profile || d.dispatcher,
		sourceId: d.session_id,
		summary: prompt ?? d.detail ?? d.reason,
		detail: [d.reason.replace(/_/g, ' '), d.detail].filter(Boolean).join(': '),
		href: d.superseded_by ? sessionHref(d.superseded_by) : null,
		retry: state === 'failed' && !d.rerun_blocked,
		dismiss: state === 'failed',
		dispatch: d
	};
}

const ACTOR_LABEL: Record<ActorKind, () => string> = {
	user: m.events_actor_user,
	agent: m.events_actor_agent,
	daemon: m.events_actor_daemon,
	reaper: m.events_actor_reaper,
	system: m.events_actor_system
};

function actorName(actor: string, names: Names): string {
	const kind = actorKind(actor);
	const named = kind === 'agent' ? names.sessions.get(actor.slice('agent:'.length)) : undefined;
	return named ?? ACTOR_LABEL[kind]();
}

export function fromEvent(ev: EventRecord, names: Names = NO_NAMES): ActivityEntry {
	const { sessionName, machineLabel } = subjectOf(ev);
	const detail =
		ev.detail && typeof ev.detail === 'object' && Object.keys(ev.detail).length
			? JSON.stringify(ev.detail, null, 2)
			: null;
	return {
		...base,
		key: `event:${ev.id}`,
		kind: 'event',
		id: String(ev.id),
		at: Date.parse(ev.occurred_at),
		state: ev.severity === 'error' ? 'failed' : 'ok',
		outcome: ev.kind,
		source: sessionName ?? machineLabel ?? actorName(ev.actor, names),
		sourceId: ev.session_id ?? ev.machine_id ?? ev.actor,
		summary: ev.summary,
		detail,
		href: eventSessionHref(ev)
	};
}

export function fromNotification(n: Notification, names: Names = NO_NAMES): ActivityEntry {
	const state: ActivityState =
		n.state === 'expired' || n.decision === 'dismissed'
			? 'cancelled'
			: n.state === 'acted' || n.state === 'resolved'
				? 'ok'
				: 'pending';
	return {
		...base,
		key: `notification:${n.id}`,
		kind: 'notification',
		id: n.id,
		at: Date.parse(n.created_at),
		state,
		outcome: n.decision ?? n.state,
		source: (n.session_id && names.sessions.get(n.session_id)) || n.kind.replace(/_/g, ' '),
		sourceId: n.session_id ?? n.subject_id,
		summary: n.title,
		detail: n.body,
		href: noticeHref(n) ?? null
	};
}

export function fromItem(item: ActivityItem, names: Names = NO_NAMES): ActivityEntry | null {
	if (item.kind === 'inbox' && item.inbox) return fromInbox(item.inbox as unknown as InboxEvent, names);
	if (item.kind === 'dispatch' && item.dispatch) return fromDispatch(item.dispatch);
	if (item.kind === 'event' && item.event) return fromEvent(item.event, names);
	if (item.kind === 'notification' && item.notification) return fromNotification(item.notification, names);
	return null;
}

/** A row that changed state between two page loads can come back on a later page. */
export function entriesOf(items: ActivityItem[], names: Names = NO_NAMES): ActivityEntry[] {
	const seen = new Set<string>();
	const out: ActivityEntry[] = [];
	for (const item of items) {
		const e = fromItem(item, names);
		if (!e || seen.has(e.key)) continue;
		seen.add(e.key);
		out.push(e);
	}
	return out;
}

export interface ActivityFilters {
	kinds: ActivityKind[];
	states: ActivityState[];
	q: string;
	from: string | null;
	to: string | null;
}

export const NO_FILTERS: ActivityFilters = { kinds: [], states: [], q: '', from: null, to: null };

const DAY = /^\d{4}-\d{2}-\d{2}$/;

function listParam<T extends string>(raw: string | null, allowed: readonly T[]): T[] {
	const want = new Set((raw ?? '').split(',').filter(Boolean));
	return allowed.filter((v) => want.has(v));
}

export function parseFilters(params: Pick<URLSearchParams, 'get'>): ActivityFilters {
	const day = (k: string) => {
		const v = params.get(k);
		return v && DAY.test(v) ? v : null;
	};
	return {
		kinds: listParam(params.get('kind'), KINDS),
		states: listParam(params.get('state'), STATES),
		q: params.get('q')?.trim() ?? '',
		from: day('from'),
		to: day('to')
	};
}

export function filtersToParams(f: ActivityFilters, params: { toString(): string } = ''): URLSearchParams {
	const out = new URLSearchParams(params.toString());
	const set = (k: string, v: string | null) => (v ? out.set(k, v) : out.delete(k));
	set('kind', f.kinds.join(','));
	set('state', f.states.join(','));
	set('q', f.q.trim());
	set('from', f.from);
	set('to', f.to);
	return out;
}

export function isFiltered(f: ActivityFilters): boolean {
	return f.kinds.length > 0 || f.states.length > 0 || f.q !== '' || f.from !== null || f.to !== null;
}

function localDay(day: string, offset = 0): string {
	const [y, m, d] = day.split('-').map(Number);
	return new Date(y, m - 1, d + offset).toISOString();
}

export function activityParams(f: ActivityFilters, cursor: string | null, limit: number): Record<string, string> {
	const q: Record<string, string> = { limit: String(limit), order: f.states.length ? 'time' : 'problems' };
	if (f.kinds.length) q.kind = f.kinds.join(',');
	if (f.states.length) q.state = f.states.join(',');
	if (f.q) q.q = f.q;
	if (f.from) q.from = localDay(f.from);
	if (f.to) q.to = localDay(f.to, 1);
	if (cursor) q.cursor = cursor;
	return q;
}

export function dayKey(at: number): string {
	const d = new Date(at);
	const pad = (n: number) => String(n).padStart(2, '0');
	return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

export interface DayGroup {
	day: string;
	entries: ActivityEntry[];
}

export function byDay(sorted: ActivityEntry[]): DayGroup[] {
	const out: DayGroup[] = [];
	for (const e of sorted) {
		const day = dayKey(e.at);
		const last = out.at(-1);
		if (last?.day === day) last.entries.push(e);
		else out.push({ day, entries: [e] });
	}
	return out;
}

export interface ActivityView {
	problems: DayGroup[];
	rest: DayGroup[];
	problemCount: number;
	restCount: number;
}

/** `entries` arrive in server order: failures first unless a state is chosen. */
export function view(entries: ActivityEntry[], f: ActivityFilters): ActivityView {
	const split = f.states.length === 0;
	const problems = split ? entries.filter((e) => e.state === 'failed') : [];
	const rest = split ? entries.filter((e) => e.state !== 'failed') : entries;
	return {
		problems: byDay(problems),
		rest: byDay(rest),
		problemCount: problems.length,
		restCount: rest.length
	};
}

/** By the calendar: a local day is not always 24 hours long. */
export function dayBefore(day: string): string {
	return new Date(Date.parse(`${day}T00:00:00Z`) - 86_400_000).toISOString().slice(0, 10);
}

export function daysAgo(day: string, now: number = Date.now()): number | null {
	const today = dayKey(now);
	if (day === today) return 0;
	return day === dayBefore(today) ? 1 : null;
}
