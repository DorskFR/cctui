import { afterAll, expect, it } from 'vitest';
import type { EventRecord } from '@bindings/EventRecord';
import { foldChildCreations, isChildCreation } from './eventFold';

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

const ev = (kind: string, detail: unknown, machine_id: string) => ({ kind, detail, machine_id }) as unknown as EventRecord;
/** An event with the parent whose child it creates, if it does. */
const KINDS: [EventRecord, string | null][] = [
	[ev('session.created', { origin: 'child', parent_session_id: 'p' }, 'm1'), 'p'], [ev('session.created', { origin: 'child', parent_session_id: 'p' }, 'm2'), 'p'],
	[ev('session.created', { origin: 'child', parent_session_id: 'q' }, 'm1'), 'q'], [ev('session.created', { origin: 'child' }, 'm1'), ''],
	[ev('session.created', { origin: 'spawned', parent_session_id: 'p' }, 'm1'), null], [ev('session.ended', { origin: 'child', parent_session_id: 'p' }, 'm1'), null],
	[ev('session.created', null, 'm1'), null], [ev('session.created', ['child'], 'm1'), null]
];

// Children of one parent created in a row become one item, from `min` on, keyed by its oldest so that
// a newer one keeps the key, with the machine when it is one; every event stays, in order. All rows of
// up to four of eight events, for two values of `min`. Children of unknown parents count as one's.
it('folds children created in a row', () => {
	for (const [e, parent] of KINDS) same(e, isChildCreation(e), parent !== null);
	const walk = (list: typeof KINDS) => {
		const rows = list.map(([e], i) => ({ ...e, id: 9 - i }));
		for (const min of [2, 3]) {
			const starts = list.flatMap(([, parent], i) => (i === 0 || parent === null || parent !== list[i - 1][1] ? [i] : []));
			const want = starts.flatMap((from, k): object[] => {
				const events = rows.slice(from, starts[k + 1]);
				const parent = list[from][1];
				if (parent === null || events.length < min) return events.map((event) => ({ type: 'row', event }));
				const machines = new Set(events.map((e) => e.machine_id));
				return [{ type: 'fold', key: `fold-${parent}-${events.at(-1)?.id}`, events, machineId: machines.size === 1 ? events[0].machine_id : null }];
			});
			same([rows, min], foldChildCreations(rows, min === 2 ? undefined : min), want);
		}
		if (list.length < 4) for (const k of KINDS) walk([...list, k]);
	};
	walk([]);
	settle();
});
