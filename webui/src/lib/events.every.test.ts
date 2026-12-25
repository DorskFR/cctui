import { afterAll, expect, it } from 'vitest';
import type { EventRecord } from '@bindings/EventRecord';
import {
	actorKind,
	appendPage,
	filterQuery,
	formatRow,
	kindFamily,
	kindVerb,
	machineHistory,
	matchesFilters,
	mergeLive,
	nextCursor,
	pagesJoin,
	sessionIdOf,
	type EventFilters
} from './events';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 10) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

const orders = <T>(list: readonly T[]): T[][] =>
	list.length < 2 ? [[...list]] : list.flatMap((x, i) => orders([...list.slice(0, i), ...list.slice(i + 1)]).map((rest) => [x, ...rest]));

const event = (over: Partial<EventRecord> = {}): EventRecord => ({
	id: 1, occurred_at: '2026-10-07T10:00:00Z', kind: 'session.ended', severity: 'info', session_id: 's1', machine_id: 'm1', user_id: null,
	actor: 'daemon', summary: 'ended', detail: {}, ...over
});

const KINDS: [string, string, string][] = [
	['session.ended', 'session', 'ended'], ['session.auto_resumed_by_user', 'session', 'auto resumed by user'], ['machine.offline', 'machine', 'offline'],
	['machine.daemon_connected', 'machine', 'daemon connected'], ['system.reaper_ran', 'system', 'reaper ran'], ['sessions.x', 'other', 'x'], ['Session.x', 'other', 'x'],
	['plugin.a.b_c', 'other', 'a.b c'], ['bare', 'other', 'bare'], ['', 'other', '']
];

// A live row shows exactly when the server's list for the same filters holds it: `kind` is a prefix there,
// severity and machine are equal. Every filter the bar can set, on every kind, severity and machine.
it('filters live rows like the list', () => {
	for (const family of ['all', 'session', 'machine', 'system'] as const) for (const severity of ['all', 'info', 'warn', 'error'] as const) for (const machineId of [null, 'm1', 'm2']) {
		const filters: EventFilters = { family, severity, machineId };
		const q = filterQuery(filters);
		same(filters, [q.kind, q.severity, q.machine_id], [family === 'all' ? undefined : `${family}.`, severity === 'all' ? undefined : severity, machineId ?? undefined]);
		for (const [kind] of KINDS) for (const level of ['info', 'warn', 'error']) for (const machine_id of [null, 'm1', 'm2']) {
			const listed = (family === 'all' || kind.startsWith(`${family}.`)) && (severity === 'all' || level === severity) && (machineId === null || machine_id === machineId);
			same([filters, kind, level, machine_id], matchesFilters(event({ kind, severity: level, machine_id }), filters), listed);
		}
	}
	for (const [kind, family] of KINDS) same(kind, matchesFilters(event({ kind }), { family: 'other', severity: 'all', machineId: '' }), family === 'other');
	settle();
});

// Live rows and fetched pages give every row once, newest first, whatever arrives in which order. Every
// arrival order of four rows on every page they may already be on, and every cut of eight rows into two
// pages with every overlap.
it('loses and doubles no row', () => {
	const ids = (rows: EventRecord[]) => rows.map((r) => r.id);
	for (const order of orders([1, 2, 3, 4])) for (let set = 0; set < 64; set++) {
		const shown = [6, 5, 4, 3, 2, 1].filter((id) => set & (1 << (id - 1))).map((id) => event({ id }));
		let rows = shown;
		for (const id of order) {
			const before = rows;
			rows = mergeLive(rows, event({ id }));
			if (before.some((r) => r.id === id)) same([order, set, id], rows === before, true);
		}
		same([order, set], ids(rows), [6, 5, 4, 3, 2, 1].filter((id) => id < 5 || set & (1 << (id - 1))));
	}
	const all = [8, 7, 6, 5, 4, 3, 2, 1].map((id) => event({ id }));
	for (let cut = 0; cut <= 8; cut++) for (let from = 0; from <= cut; from++) for (let to = cut; to <= 8; to++) {
		const rows = appendPage(all.slice(0, cut), all.slice(from, to));
		same([cut, from, to], [ids(rows), nextCursor(rows)], [ids(all.slice(0, to)), to ? 9 - to : null]);
	}
	settle();
});

// A row says what happened, who did it and to what, also for a kind it doesn't know and a subject that is
// gone. Every kind with every actor and severity, and every shape of the details.
it('writes the row', () => {
	const actors = [['user:1', 'user'], ['agent:s', 'agent'], ['daemon', 'daemon'], ['reaper', 'reaper'], ['system', 'system'], ['user', 'system'], ['daemon:1', 'system'], ['', 'system']];
	const levels = [['info', 'info', 'active'], ['warn', 'warn', 'stale'], ['error', 'error', 'dead'], ['loud', 'info', 'active']];
	for (const [kind, family, verb] of KINDS) for (const [actor, who] of actors) for (const [severity, level, dot] of levels) {
		const row = formatRow(event({ kind, actor, severity }));
		same([kind, actor, severity], [row.family, row.verb, row.actor, row.severity, row.dot], [family, verb, who, level, dot]);
		same([kind, actor], [kindFamily(kind), kindVerb(kind), actorKind(actor)], [family, verb, who]);
	}
	const names: [unknown, string | null][] = [['é', 'é'], ['', null], [7, null], [null, null], [undefined, null]];
	for (const [name, a] of names) for (const [label, b] of names) for (const [gone, c] of names) for (const [session_id, href] of [['s1', '/sessions/s1'], ['a/b ?', '/sessions/a%2Fb%20%3F'], [null, null]] as const) {
		const ev = event({ session_id, detail: { session_name: name, machine_label: label, session_id: gone } as EventRecord['detail'] });
		const row = formatRow(ev);
		same([name, label, gone, session_id], [row.sessionName, row.machineLabel, row.sessionHref, sessionIdOf(ev)], [a, b, href, session_id ?? c]);
	}
	for (const detail of [null, 'session_name', 7, [], ['x'], true]) {
		const row = formatRow(event({ detail: detail as EventRecord['detail'], session_id: null }));
		same(detail, [row.sessionName, row.machineLabel, row.sessionHref], [null, null, null]);
	}
	const known = ['enrolled', 'online', 'stale', 'offline', 'daemon_connected', 'daemon_disconnected', 'updated', 'revoked', 'deleted'].map((verb) => event({ kind: `machine.${verb}` }));
	same('history', machineHistory([...known, event(), event({ kind: 'machine.odd' }), event({ kind: 'online' })]).map((r) => r.kind), known.map((r) => r.kind));
	settle();
});

// The first page is fetched again after new events, while later pages are open: what is shown has no
// hole, newest first. Pages of 3, up to 9 stored rows, 3 later pages and 8 new events.
it('shows no hole after a refetch', () => {
	const newest = (total: number, before = total + 1) => {
		const ids = Array.from({ length: Math.min(3, before - 1) }, (_, i) => before - 1 - i);
		return { events: ids.map((id) => event({ id })), has_more: before - 1 > 3 };
	};
	for (let stored = 0; stored <= 9; stored++) for (let pages = 0; pages <= 3; pages++) for (let added = 0; added <= 8; added++) {
		const first = newest(stored);
		let later: EventRecord[] = [];
		let from: number | null = null;
		for (let page = 0; page < pages; page++) {
			const before = nextCursor(appendPage(first.events, later));
			if (before === null) break;
			from ??= before;
			later = appendPage(later, newest(stored, before).events);
		}
		const again = newest(stored + added);
		const joined = pagesJoin(again, from);
		const shown = appendPage(again.events, joined ? later : []).map((r) => r.id);
		same([stored, pages, added], shown, shown.map((_, i) => stored + added - i));
		// Pages that still fit stay open.
		if (added === 0) same([stored, pages, 'open'], joined, true);
	}
	same('no page yet', pagesJoin(undefined, 4), true);
	settle();
});
