import { afterAll, expect, it } from 'vitest';
import type { ActivityItem } from '@bindings/ActivityItem';
import type { EventRecord } from '@bindings/EventRecord';
import type { FailedDispatch } from '@bindings/FailedDispatch';
import type { Notification } from '@bindings/Notification';
import type { InboxEvent } from '#lib/queries/inbox.ts';
import {
	KINDS,
	NO_FILTERS,
	STATES,
	activityParams,
	dayBefore,
	dayKey,
	daysAgo,
	entriesOf,
	filtersToParams,
	fromDispatch,
	fromEvent,
	fromInbox,
	fromNotification,
	isFiltered,
	parseFilters,
	view,
	type ActivityEntry,
	type Names
} from './activity.logic';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 5) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

const names: Names = { sessions: new Map([['s1', 'Refactor']]), presets: new Map([['p1', 'Nightly']]), webhooks: new Map([['h1', 'Push']]) };
const buttons = (e: ActivityEntry) => [e.state, [e.retry && 'retry', e.dismiss && 'dismiss', e.cancel && 'cancel'].filter(Boolean).join()];

// An inbox row: dead can be tried again or put away, waiting can be cancelled, and a delivery nobody
// confirmed stays open with nothing to cancel. Every status, form and verdict.
it('reads the state of an inbox row', () => {
	const states: Record<string, [string, string]> = {
		dead: ['failed', 'retry,dismiss'], delivered: ['ok', ''], cancelled: ['cancelled', ''], pending: ['pending', 'cancel'], claimed: ['pending', 'cancel']
	};
	for (const [status, want] of Object.entries(states))
		for (const delivered_as of [null, 'reply'])
			for (const delivery_verdict of [null, 'confirmed', 'unconfirmed'])
				for (const delivered_session_id of [null, 'd 1'])
					for (const lane_key of ['session:s1', 'preset:p1:default']) {
						const e = fromInbox({ id: 'i', status, delivered_as, delivery_verdict, delivered_session_id, lane_key, source: 'human', source_id: null, body: 'b', last_error: 'why', created_at: '2026-12-01T10:00:00Z' } as InboxEvent, names);
						const open = status === 'delivered' && delivery_verdict === 'unconfirmed';
						same([status, delivery_verdict], buttons(e), open ? ['pending', ''] : want);
						same([status, delivery_verdict], e.outcome, [status, delivered_as, open && 'unconfirmed'].filter(Boolean).join(' · '));
						same([lane_key, delivered_session_id], e.href, delivered_session_id ? '/sessions/d%201' : lane_key === 'session:s1' ? '/sessions/s1' : null);
						same(e, [e.key, e.at, e.summary, e.detail, e.sourceId], ['inbox:i', Date.parse('2026-12-01T10:00:00Z'), 'b', 'why', lane_key]);
					}
	settle();
});

// Its source is the webhook's name, then the lane's, by known names only; without one the kind of
// source stands. Every lane, webhook and place of the webhook's id.
it('names where an inbox row came from', () => {
	const lanes: [string, string | null][] = [
		['session:s1', 'Refactor'], ['session:gone', null], ['preset:p1', 'Nightly'], ['preset:p1:default', 'Nightly'], ['preset:p1:ops', 'Nightly · ops'],
		['preset:gone:ops', null], ['odd', null], ['', null]
	];
	const hooks: [object | null, string | null, string | null][] = [
		[null, null, null], [{ hook_id: 'h1' }, null, 'Push'], [{ hook_id: 'h1' }, 'gone:1', 'Push'], [null, 'h1:1', 'Push'], [{ hook_id: 7 }, 'h1', 'Push'],
		[{ hook_id: 'gone' }, 'h1:1', null], [null, 'gone:1', null]
	];
	for (const [lane_key, lane] of lanes)
		for (const [payload, source_id, hook] of hooks)
			for (const source of ['webhook', 'schedule']) {
				const e = fromInbox({ lane_key, payload, source_id, source, status: 'pending', body: '', created_at: '' } as InboxEvent, names);
				const parts = [source === 'webhook' && hook, lane].filter(Boolean);
				same([lane_key, payload, source_id, source], e.source, parts.join(' → ') || source);
				same([lane_key, source_id], e.sourceId, [lane_key, source_id].filter(Boolean).join('\n'));
			}
	settle();
});

// A failed dispatch stays failed until it is dismissed or ran again; it can be tried again unless
// blocked; it goes by its first name that is set, and by the first line of its prompt.
it('reads a failed dispatch', () => {
	for (const dismissed of [false, true])
		for (const superseded_by of [null, 's 2'])
			for (const rerun_blocked of [null, 'env'])
				for (const [name, repo, profile, source] of [[' n ', 'r', 'p', 'n'], [' ', 'r', 'p', 'r'], [null, null, 'p', 'p'], [null, null, null, 'k8s']])
					for (const [prompt_head, detail, summary] of [['\n go \nx', 'why', 'go'], [' \n', 'why', 'why'], [null, 'why', 'why'], [null, null, 'never_ran_it']]) {
						const e = fromDispatch({ session_id: 'd', dispatcher: 'k8s', reason: 'never_ran_it', dispatched_at: '2026-12-01T10:00:00Z', dismissed, superseded_by, rerun_blocked, name, repo, profile, prompt_head, detail } as unknown as FailedDispatch);
						const input = [dismissed, superseded_by, rerun_blocked, source, summary];
						const failed = !dismissed && !superseded_by;
						same(input, buttons(e), [dismissed ? 'cancelled' : failed ? 'failed' : 'ok', !failed ? '' : rerun_blocked ? 'dismiss' : 'retry,dismiss']);
						same(input, [e.source, e.summary, e.detail], [source, summary, detail ? 'never ran it: why' : 'never ran it']);
						same(input, [e.outcome, e.href], superseded_by ? ['rerun', '/sessions/s%202'] : ['never_ran_it', null]);
					}
	settle();
});

// An event fails only by its severity and goes by its session, its machine, then who did it. A
// notification is history once dismissed or expired, done once acted on, else open.
it('reads events and notifications', () => {
	const actors = [['user:u', 'by you'], ['agent:s1', 'Refactor'], ['agent:gone', 'by an agent'], ['daemon', 'daemon'], ['reaper', 'reaper'], ['system', 'system'], ['odd', 'system']];
	for (const severity of ['info', 'warn', 'error'])
		for (const [actor, who] of actors)
			for (const detail of [null, {}, { machine_label: 'dev' }, { machine_label: 'dev', session_name: 'S' }] as (null | Record<string, string>)[])
				for (const session_id of [null, 's1'])
					for (const machine_id of [null, 'm']) {
						const e = fromEvent({ id: 7, severity, actor, detail, session_id, machine_id, kind: 'k', summary: 'x', occurred_at: '' } as unknown as EventRecord, names);
						const input = [severity, actor, detail, session_id];
						same(input, buttons(e), [severity === 'error' ? 'failed' : 'ok', '']);
						same(input, [e.source, e.sourceId], [detail?.session_name ?? detail?.machine_label ?? who, session_id ?? machine_id ?? actor]);
						same(input, [e.href, e.detail], [session_id && '/sessions/s1', detail && Object.keys(detail).length ? JSON.stringify(detail, null, 2) : null]);
					}
	for (const state of ['unread', 'read', 'acted', 'resolved', 'expired'])
		for (const decision of [null, 'approve', 'dismissed'])
			for (const [session_id, source] of [['s1', 'Refactor'], ['gone', 'dispatch failed'], [null, 'dispatch failed']]) {
				const e = fromNotification({ id: 'n', state, decision, session_id, subject_id: 'sub', kind: 'dispatch_failed', title: 't', body: 'b', created_at: '' } as unknown as Notification, names);
				const old = state === 'expired' || decision === 'dismissed';
				same([state, decision], buttons(e), [old ? 'cancelled' : state === 'acted' || state === 'resolved' ? 'ok' : 'pending', '']);
				same([state, decision, session_id], [e.outcome, e.source, e.sourceId, e.summary, e.detail], [decision ?? state, source, session_id ?? 'sub', 't', 'b']);
			}
	settle();
});

// A row that comes twice is listed once, where it came first, and one without its record is left out.
it('lists each row once', () => {
	const items = [
		{ kind: 'event', event: { id: 1, actor: 'daemon', kind: 'k' } }, { kind: 'dispatch', dispatch: { session_id: '1', reason: 'r' } },
		{ kind: 'inbox', inbox: { id: '1', lane_key: '' } }, { kind: 'notification', notification: { id: '1', kind: 'k' } }, { kind: 'event' }, { kind: 'odd' }
	] as unknown as ActivityItem[];
	const keys = ['event:1', 'dispatch:1', 'inbox:1', 'notification:1', null, null];
	const walk = (list: ActivityItem[]) => {
		const want = list.map((i) => keys[items.indexOf(i)]).filter((k) => k !== null);
		same(want, entriesOf(list, names).map((e) => e.key), [...new Set(want)]);
		if (list.length < 3) for (const i of items) walk([...list, i]);
	};
	walk([]);
	settle();
});

// Filters go into the address and come back; what is unknown there is ignored and other parameters
// stay. A chosen state asks for time order. Every set of kinds and states.
it('keeps the filters in the address', () => {
	const pick = <T>(of: readonly T[], set: number) => of.filter((_, i) => set & (1 << i));
	for (let a = 0; a < 16; a++)
		for (let b = 0; b < 16; b++)
			for (const [q, from, to] of [['', null, null], ['ci', '2026-12-01', null], ['a b', null, '2026-12-31']]) {
				const f = { kinds: pick(KINDS, a), states: pick(STATES, b), q: q ?? '', from, to };
				const params = filtersToParams(f, 'record=1&kind=old&state=old&q=old&from=old&to=old');
				same(f, parseFilters(params), f);
				same(f, params.get('record'), '1');
				same(f, [...params.keys()].length, 1 + [a, b, q, from, to].filter(Boolean).length);
				same(f, isFiltered(f), a + b > 0 || q !== '');
				same(f, activityParams(f, q || null, 20), {
					limit: '20', order: b ? 'time' : 'problems', ...(a ? { kind: f.kinds.join(',') } : {}), ...(b ? { state: f.states.join(',') } : {}), ...(q ? { q } : {}),
					...(from ? { from: new Date(2026, 11, 1).toISOString() } : {}), ...(to ? { to: new Date(2027, 0, 1).toISOString() } : {}), ...(q ? { cursor: q } : {})
				});
			}
	same('odd', parseFilters(new URLSearchParams('kind=event,odd,inbox,event&state=,&q=%20x%20&from=1.12.&to=')), { ...NO_FILTERS, kinds: ['inbox', 'event'], q: 'x' });
	settle();
});

// Failures stand apart until a state is chosen; both parts are cut into local days in the order
// given. Every list of up to four of four rows.
it('cuts the log into days', () => {
	const rows = [['2026-12-02T00:00:00', 'failed'], ['2026-12-02T23:59:59', 'ok'], ['2026-12-01T23:59:59', 'pending'], ['2026-12-01T00:00:00', 'failed']]
		.map(([at, state]) => ({ at: Date.parse(at), day: at.slice(0, 10), state }) as unknown as ActivityEntry & { day: string });
	const days = (list: typeof rows) => {
		const out: unknown[] = [];
		list.forEach((e, i) => {
			if (e.day !== list[i - 1]?.day) out.push({ day: e.day, entries: list.slice(i).slice(0, [...list.slice(i), null].findIndex((x) => x?.day !== e.day)) });
		});
		return out;
	};
	const walk = (list: typeof rows) => {
		for (const states of [[], ['ok' as const]]) {
			const problems = list.filter((e) => !states.length && e.state === 'failed');
			const rest = list.filter((e) => !problems.includes(e));
			same([list, states], view(list, { ...NO_FILTERS, states }), { problems: days(problems), rest: days(rest), problemCount: problems.length, restCount: rest.length });
		}
		if (list.length < 4) for (const r of rows) walk([...list, r]);
	};
	walk([]);
	settle();
});

// Yesterday is the calendar's day before today, however long that was, and nothing else has a name.
// Every day of four years, a leap day among them, and every half hour of one year in the time zone
// the tests run in.
it('knows yesterday', () => {
	let last = '2023-12-31';
	for (const [month, days] of [2024, 2025, 2026, 2027].flatMap((y) =>
		[31, y % 4 ? 28 : 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31].map((n, m) => [`${y}-${String(m + 1).padStart(2, '0')}`, n] as const)
	))
		for (let d = 1; d <= days; d++) {
			const day = `${month}-${String(d).padStart(2, '0')}`;
			same(day, dayBefore(day), last);
			last = day;
		}
	const calendar = new Intl.DateTimeFormat('sv-SE');
	for (let at = Date.UTC(2026, 0, 1); at < Date.UTC(2027, 0, 1); at += 1_800_000) {
		const today = calendar.format(at);
		same(at, dayKey(at), today);
		same(at, [daysAgo(today, at), daysAgo(dayBefore(today), at), daysAgo(dayBefore(dayBefore(today)), at), daysAgo('2027-01-02', at)], [0, 1, null, null]);
	}
	settle();
});
