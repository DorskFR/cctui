import { describe, expect, it } from 'vitest';
import type { ActivityItem } from '@bindings/ActivityItem';
import type { EventRecord } from '@bindings/EventRecord';
import type { FailedDispatch } from '@bindings/FailedDispatch';
import type { Notification } from '@bindings/Notification';
import type { InboxEvent } from '#lib/queries/inbox.ts';
import {
	NO_FILTERS,
	activityParams,
	byDay,
	entriesOf,
	filtersToParams,
	fromDispatch,
	fromEvent,
	fromInbox,
	fromNotification,
	parseFilters,
	view,
	type ActivityEntry,
	type Names
} from './activity.logic';

const PRESET = '0b5e6c1a-2f7d-4c1e-9d3a-6f2b8e4a1c90';
const HOOK = '5d1c9a7e-3b2f-4e8a-9c6d-1a2b3c4d5e6f';
const names: Names = {
	sessions: new Map([['s-1', 'Refactor the dispatcher']]),
	presets: new Map([[PRESET, 'Nightly CI triage']]),
	webhooks: new Map([[HOOK, 'GitHub PR opened']])
};

function inbox(over: Partial<InboxEvent> = {}): InboxEvent {
	return {
		id: 'i-1',
		lane_id: 'l-1',
		lane_key: `preset:${PRESET}:default`,
		source: 'schedule',
		source_id: null,
		body: 'run the nightly',
		payload: null,
		status: 'delivered',
		not_before: '2026-12-01T10:00:00Z',
		expires_at: null,
		attempts: 1,
		last_error: null,
		batch_id: null,
		delivered_session_id: 'a881d085-0000',
		delivered_as: 'spawn',
		created_at: '2026-12-01T10:00:00Z',
		delivered_at: '2026-12-01T10:00:01Z',
		...over
	};
}

function dispatch(over: Partial<FailedDispatch> = {}): FailedDispatch {
	return {
		session_id: 'd-1',
		dispatcher: 'k8s',
		name: 'Deploy preview',
		reason: 'never_registered',
		detail: 'pod never started',
		prompt_head: '\nship the preview\nmore',
		dispatched_at: '2026-12-02T09:00:00Z',
		...over
	};
}

function event(over: Partial<EventRecord> = {}): EventRecord {
	return {
		id: 7,
		occurred_at: '2026-12-02T08:00:00Z',
		kind: 'session.ended',
		severity: 'info',
		session_id: 's-1',
		machine_id: null,
		user_id: null,
		actor: 'daemon',
		summary: 'session ended',
		detail: { session_name: 'Refactor the dispatcher' },
		...over
	};
}

function notice(over: Partial<Notification> = {}): Notification {
	return {
		id: 'n-1',
		user_id: 'u-1',
		kind: 'outcome_result',
		severity: 'info',
		session_id: 's-1',
		machine_id: null,
		subject_kind: null,
		subject_id: null,
		collapse_key: null,
		title: 'Release 1.2 shipped',
		body: null,
		tags: null,
		actions: [],
		state: 'resolved',
		repeat_count: 1,
		decision: 'dismissed',
		decision_note: null,
		acted_channel: null,
		acted_by: null,
		resolved_reason: 'dismissed',
		created_at: '2026-12-02T07:00:00Z',
		updated_at: '2026-12-02T07:00:00Z',
		read_at: null,
		acted_at: null,
		resolved_at: '2026-12-02T07:05:00Z',
		expires_at: null,
		...over
	} as Notification;
}

describe('mapping each log onto one row shape', () => {
	it('names a preset lane by its preset, never by the raw lane key', () => {
		const e = fromInbox(inbox(), names);
		expect(e.source).toBe('Nightly CI triage');
		expect(e.sourceId).toBe(`preset:${PRESET}:default`);
		expect(e.state).toBe('ok');
		expect(e.outcome).toBe('delivered · spawn');
		expect(e.href).toBe('/sessions/a881d085-0000');
		expect(fromInbox(inbox({ lane_key: `preset:${PRESET}:ops` }), names).source).toBe('Nightly CI triage · ops');
	});

	it('falls back to the source word when the lane has no known name', () => {
		const e = fromInbox(inbox({ lane_key: 'preset:ffff:default', source: 'webhook' }), names);
		expect(e.source).toBe('webhook');
		expect(e.source).not.toContain('ffff');
		expect(fromInbox(inbox({ lane_key: 's-9' }), names).source).toBe('schedule');
		expect(fromInbox(inbox({ lane_key: 'session:s-1' }), names).source).toBe('Refactor the dispatcher');
	});

	it('names a webhook delivery by its webhook and target, keeping raw ids for the tooltip', () => {
		const viaPayload = fromInbox(
			inbox({ source: 'webhook', source_id: `${HOOK}:d-1`, payload: { hook_id: HOOK } }),
			names
		);
		expect(viaPayload.source).toBe('GitHub PR opened → Nightly CI triage');
		expect(viaPayload.sourceId).toBe(`preset:${PRESET}:default\n${HOOK}:d-1`);
		const viaSourceId = fromInbox(inbox({ source: 'webhook', source_id: `${HOOK}:d-2` }), names);
		expect(viaSourceId.source).toBe('GitHub PR opened → Nightly CI triage');
		const gonePreset = fromInbox(
			inbox({ lane_key: 'preset:ffff:default', source: 'webhook', source_id: `${HOOK}:d-3` }),
			names
		);
		expect(gonePreset.source).toBe('GitHub PR opened');
		const unknownHook = fromInbox(inbox({ source: 'webhook', source_id: 'ffff:d-4' }), names);
		expect(unknownHook.source).toBe('Nightly CI triage');
	});

	it('never shows a uuid as the primary label of an inbox row', () => {
		const uuid = /[0-9a-f]{8}-[0-9a-f]{4}/;
		const rows = [
			inbox({ source: 'webhook', source_id: `${HOOK}:d-1` }),
			inbox({ lane_key: `preset:${HOOK}:default`, source: 'webhook', source_id: `${PRESET}:d-1` }),
			inbox({ lane_key: 'session:7f3e2a10-1111-2222-3333-444455556666', source: 'human' })
		];
		for (const r of rows) expect(fromInbox(r, names).source).not.toMatch(uuid);
	});

	it('offers Retry and Dismiss on a dead inbox event and Cancel on a pending one', () => {
		const dead = fromInbox(inbox({ status: 'dead', last_error: 'lane gone' }));
		expect([dead.state, dead.retry, dead.dismiss, dead.detail]).toEqual(['failed', true, true, 'lane gone']);
		const queued = fromInbox(inbox({ status: 'claimed', delivered_session_id: null }));
		expect([queued.state, queued.cancel, queued.retry, queued.dismiss]).toEqual(['pending', true, false, false]);
		expect(fromInbox(inbox()).dismiss).toBe(false);
	});

	it('shows a reply the daemon never confirmed as unresolved, with nothing to cancel', () => {
		const e = fromInbox(
			inbox({
				delivered_as: 'reply',
				delivery_verdict: 'unconfirmed',
				last_error: 'the daemon never confirmed this delivery; it was not resent automatically'
			})
		);
		expect([e.state, e.outcome, e.cancel, e.retry]).toEqual(['pending', 'delivered · reply · unconfirmed', false, false]);
		expect(e.detail).toContain('never confirmed');
		expect(fromInbox(inbox({ delivered_as: 'reply', delivery_verdict: 'confirmed' })).state).toBe('ok');
	});

	it('marks a dispatch failed until it is rerun or dismissed', () => {
		const d = fromDispatch(dispatch());
		expect([d.state, d.retry, d.dismiss]).toEqual(['failed', true, true]);
		expect(d.dispatch?.session_id).toBe('d-1');
		expect(d.source).toBe('Deploy preview');
		expect(d.summary).toBe('ship the preview');
		expect(d.detail).toBe('never registered: pod never started');
		expect(fromDispatch(dispatch({ rerun_blocked: 'env' })).retry).toBe(false);
		const rerun = fromDispatch(dispatch({ superseded_by: 's-2' }));
		expect([rerun.state, rerun.href, rerun.dismiss]).toEqual(['ok', '/sessions/s-2', false]);
		expect(fromDispatch(dispatch({ dismissed: true })).state).toBe('cancelled');
		expect(fromDispatch(dispatch({ name: null, repo: 'cctui' })).source).toBe('cctui');
	});

	it('reads events by their session name and fails only error-severity ones', () => {
		const e = fromEvent(event());
		expect([e.state, e.source, e.outcome, e.href]).toEqual([
			'ok',
			'Refactor the dispatcher',
			'session.ended',
			'/sessions/s-1'
		]);
		expect(fromEvent(event({ severity: 'error' })).state).toBe('failed');
		expect(fromEvent(event({ detail: {}, actor: 'reaper' })).source).toBe('reaper');
	});

	it('names an event actor by its session or its kind, the raw actor only in the tooltip', () => {
		const bare = { detail: {}, session_id: null };
		const agent = fromEvent(event({ ...bare, actor: 'agent:s-1' }), names);
		expect([agent.source, agent.sourceId]).toEqual(['Refactor the dispatcher', 'agent:s-1']);
		expect(fromEvent(event({ ...bare, actor: 'agent:gone' }), names).source).toBe('by an agent');
		const user = fromEvent(event({ ...bare, actor: `user:${HOOK}` }), names);
		expect([user.source, user.sourceId]).toEqual(['by you', `user:${HOOK}`]);
	});

	it('lists dismissed notifications as cancelled history with their session name', () => {
		const n = fromNotification(notice(), names);
		expect([n.state, n.outcome, n.source, n.summary]).toEqual([
			'cancelled',
			'dismissed',
			'Refactor the dispatcher',
			'Release 1.2 shipped'
		]);
		expect(n.href).toBe('/sessions?session=s-1');
		expect(fromNotification(notice({ state: 'acted', decision: 'approve' })).state).toBe('ok');
		expect(fromNotification(notice({ state: 'read', decision: null })).state).toBe('pending');
		expect(fromNotification(notice({ state: 'expired', decision: 'expired' })).state).toBe('cancelled');
		expect(fromNotification(notice({ session_id: null, kind: 'dispatch_failed' })).source).toBe(
			'dispatch failed'
		);
	});
});

describe('filters', () => {
	it('round-trips through the URL and keeps unrelated params', () => {
		const params = new URLSearchParams('kind=dispatch,bogus,event&state=failed&q=%20ci%20&from=2026-12-01&to=nope&record=d-1');
		const f = parseFilters(params);
		expect(f).toEqual({ kinds: ['dispatch', 'event'], states: ['failed'], q: 'ci', from: '2026-12-01', to: null });
		const out = filtersToParams({ ...f, states: [] }, params);
		expect(out.get('record')).toBe('d-1');
		expect(out.has('state')).toBe(false);
		expect(out.has('to')).toBe(false);
		expect(parseFilters(out)).toEqual({ ...f, states: [] });
	});

	it('asks the server for problems first until a state is chosen, local days as instants', () => {
		expect(activityParams(NO_FILTERS, null, 50)).toEqual({ limit: '50', order: 'problems' });
		const f = { kinds: ['inbox', 'event'], states: ['failed', 'ok'], q: 'ci', from: '2026-12-01', to: '2026-12-02' } as const;
		expect(activityParams({ ...f, kinds: [...f.kinds], states: [...f.states] }, 'c-1', 20)).toEqual({
			limit: '20',
			order: 'time',
			kind: 'inbox,event',
			state: 'failed,ok',
			q: 'ci',
			from: new Date(2026, 11, 1).toISOString(),
			to: new Date(2026, 11, 3).toISOString(),
			cursor: 'c-1'
		});
	});
});

describe('one server-merged log', () => {
	const at = (iso: string, key: string, state: ActivityEntry['state'] = 'ok'): ActivityEntry => ({
		...fromEvent(event()),
		key,
		at: Date.parse(iso),
		state
	});
	const item = (over: Partial<ActivityItem>): ActivityItem => ({
		kind: 'event',
		state: 'ok',
		at: '2026-12-02T08:00:00Z',
		...over
	});

	it('maps each item through its kind and drops a repeat of a row already listed', () => {
		const items: ActivityItem[] = [
			item({ kind: 'dispatch', state: 'failed', dispatch: dispatch() }),
			item({ kind: 'inbox', inbox: inbox() as unknown as ActivityItem['inbox'] }),
			item({ kind: 'event', event: event() }),
			item({ kind: 'notification', notification: notice() }),
			item({ kind: 'event', event: event() }),
			item({ kind: 'event' })
		];
		const entries = entriesOf(items, names);
		expect(entries.map((e) => e.key)).toEqual(['dispatch:d-1', 'inbox:i-1', 'event:7', 'notification:n-1']);
		expect(entries[1].source).toBe('Nightly CI triage');
	});

	it('keeps the server order and groups by local day', () => {
		const rows = [at('2026-12-02T10:00:00', 'c'), at('2026-12-01T10:00:00', 'a'), at('2026-12-01T10:00:00', 'b')];
		expect(byDay(rows).map((g) => [g.day, g.entries.map((e) => e.key)])).toEqual([
			['2026-12-02', ['c']],
			['2026-12-01', ['a', 'b']]
		]);
	});

	it('puts failures in their own section by default and lists them flat once a state is chosen', () => {
		const rows = [at('2026-12-01T10:00:00', 'dead', 'failed'), at('2026-12-02T10:00:00', 'ok')];
		const v = view(rows, NO_FILTERS);
		expect(v.problems.flatMap((g) => g.entries.map((e) => e.key))).toEqual(['dead']);
		expect(v.rest.flatMap((g) => g.entries.map((e) => e.key))).toEqual(['ok']);
		const chosen = view(rows, { ...NO_FILTERS, states: ['failed', 'ok'] });
		expect(chosen.problemCount).toBe(0);
		expect(chosen.rest.flatMap((g) => g.entries.map((e) => e.key))).toEqual(['dead', 'ok']);
	});
});
