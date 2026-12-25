import { afterAll, expect, it } from 'vitest';
import type { AgentEvent } from '@bindings/AgentEvent';
import { agentActivityAt, formatElapsed, lastProseLine, toolInvocationSummary, truncate, workingAfter } from './activity';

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

const texts = (of: string[], max: number): string[] => (max === 0 ? [''] : ['', ...of.flatMap((c) => texts(of, max - 1).map((t) => c + t))]);
const cut = (s: string) => (s.length > 140 ? `${s.slice(0, 139)}…` : s);

// A summary is one line, every run of white space one blank, cut to 140 characters with the dots
// counted. Every text of up to five of four signs, and the lengths around the cut.
it('writes one short line', () => {
	for (const text of texts(['a', ' ', '\n', '\t'], 5)) {
		const line = (text.match(/a+/g) ?? []).join(' ');
		same(text, truncate(text), line);
		const last = text.split('\n').findLast((l) => l.includes('a'));
		same(text, lastProseLine(text), last === undefined ? null : (last.match(/a+/g) ?? []).join(' '));
	}
	for (const n of [139, 140, 141, 500]) {
		const long = 'x'.repeat(n);
		same(n, truncate(long), cut(long));
		same(n, lastProseLine(`a\n${long}`), cut(long));
		same(n, truncate(long, n - 1), `${'x'.repeat(n - 2)}…`);
	}
	settle();
});

// The first of the known fields that holds text says what a tool does, a command after a dollar sign;
// without one, the first other text of at most 200 characters. Every pair of the twelve known fields
// and an unknown one, in both orders, with text, blank or something else in the first.
it('sums up a tool call', () => {
	const known = ['command', 'file_path', 'notebook_path', 'path', 'url', 'pattern', 'query', 'prompt', 'description', 'subagent_type', 'skill', 'to'];
	const keys = [...known, 'other', 'other2'];
	const say = (key: string) => (key === 'command' ? '$ v' : 'v') + key;
	keys.forEach((a, i) => {
		keys.forEach((b, j) => {
			if (a === b) return;
			const first = Math.min(i, j) < 12 ? keys[Math.min(i, j)] : a;
			same([a, b], toolInvocationSummary('T', { [a]: `v${a}`, [b]: `v${b}` }), say(first));
			for (const none of ['', ' \n', 7, null, ['v'], { v: 1 }]) same([a, none, b], toolInvocationSummary('T', { [a]: none, [b]: `v${b}` }), say(b));
		});
	});
	for (const n of [200, 201]) {
		const long = 'x'.repeat(n);
		same(n, toolInvocationSummary('T', { other: long }), n === 200 ? cut(long) : '');
		same(n, toolInvocationSummary('T', { other: long, other2: 'v' }), n === 200 ? cut(long) : 'v');
		same(n, toolInvocationSummary('T', { command: long }), cut(`$ ${long}`));
	}
	for (const none of [null, undefined, 42, 'text', {}, []]) same(none, toolInvocationSummary('T', none), '');
	settle();
});

// Whole seconds passed, in at most two units, never below zero. Both ends of every second of
// 25 hours around each minute.
it('writes the time passed', () => {
	for (let minute = 0; minute <= 1500; minute++)
		for (const s of [0, 1, 59])
			for (const ms of [0, 999]) {
				const [h, m] = [Math.floor(minute / 60), minute % 60];
				const want = h ? `${h}h ${m}m` : m ? `${m}m ${s}s` : `${s}s`;
				same([minute, s, ms], formatElapsed((minute * 60 + s) * 1000 + ms), want);
			}
	same('skew', formatElapsed(-5000), '0s');
	settle();
});

/** Every event there is: what it makes of the turn (null leaves it), and whether it touches the cache. */
const EVENTS: [object, boolean | null, boolean][] = [
	[{ type: 'text', meta: false }, true, true], [{ type: 'text', meta: true }, null, false],
	[{ type: 'tool_call' }, true, true], [{ type: 'tool_result' }, true, true], [{ type: 'reply' }, true, true],
	[{ type: 'heartbeat' }, null, false], [{ type: 'turn_summary' }, null, false], [{ type: 'compact_summary' }, null, false],
	[{ type: 'context_reset' }, null, false], [{ type: 'turn_end' }, false, false]
];

// The agent works after the last event that starts or ends a turn, and its last activity is the
// newest time of its traffic, whatever the order. All rows of up to three of the ten events, with
// rising, falling and equal times and one without a time.
it('follows a turn', () => {
	const walk = (list: typeof EVENTS) => {
		for (const times of [[1, 2, 3], [3, 2, 1], [2, 2, 2], [5, undefined, 1]]) {
			const events = list.map(([e], i) => ({ ...e, ts: times[i] }) as AgentEvent);
			const turn = list.findLast(([, turns]) => turns !== null)?.[1];
			const seen = list.flatMap(([, , counts], i) => (counts ? [times[i] ?? 0] : [])).filter((t) => t > 0);
			for (const before of [true, false]) same(events, events.reduce(workingAfter, before), turn ?? before);
			for (const before of [null, 2]) {
				const all = before === null ? seen : [...seen, before];
				same([events, before], events.reduce<number | null>(agentActivityAt, before), all.length ? Math.max(...all) : null);
			}
		}
		if (list.length < 3) for (const e of EVENTS) walk([...list, e]);
	};
	walk([]);
	settle();
});
