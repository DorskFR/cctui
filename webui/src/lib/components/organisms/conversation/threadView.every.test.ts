import { afterAll, expect, it } from 'vitest';
import type { AgentEvent } from '@bindings/AgentEvent';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { ThreadEntry } from '@bindings/ThreadEntry';
import type { ThreadSession } from '@bindings/ThreadSession';
import {
	PENDING_MARK_KEY,
	THREAD_START_KEY,
	anchorFor,
	landingIds,
	linePath,
	markOfEntry,
	markOfEvent,
	markOfSession,
	markerEntry,
	markerLine,
	prependEntries,
	segmentsOf,
	stripFirstTurn,
	threadLines,
	type ThreadSegment
} from './threadView';
import type { FollowupMark, Line } from './types';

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

/** Every row of `size` pieces. */
function* rows<T>(pieces: readonly T[], size: number): Generator<T[]> {
	if (size === 0) yield [];
	else for (const row of rows(pieces, size - 1)) for (const p of pieces) yield [...row, p];
}

/** Every tree of `size` sessions, as the parent of each: the one before it or one of its ancestors. */
const trees = (size: number): number[][] =>
	size === 1 ? [[-1]] : trees(size - 1).flatMap((up) => {
		const line = [];
		for (let at = up.length - 1; at >= 0; at = up[at]) line.push(at);
		return line.map((p) => [...up, p]);
	});

// The path runs from the root through the opened session, each following the one before, and goes on
// only over an archived session with a single follow-up; every session that opens on its end is a
// landing. Every tree of up to five sessions, any of them archived, opened on each.
it('finds the line of a session', () => {
	for (let size = 1; size <= 5; size++)
		for (const up of trees(size))
			for (const archived of rows([false, true], size)) {
				const tree: ThreadSession[] = up.map((p, i) => ({ id: `${i}`, working_dir: '/w', registered_at: '', parent_id: p < 0 ? null : `${p}`, archived: archived[i] }));
				const next = up.map((_, i) => up.flatMap((p, j) => (p === i ? [j] : [])));
				const goesOn = (i: number) => archived[i] && next[i].length === 1;
				const paths = up.map((_, i) => linePath(tree, `${i}`).map(Number));
				paths.forEach((path, open) => {
					const at = path.indexOf(open);
					const input = [up, archived, open];
					same([input, 'joined'], path.every((id, i) => up[id] === (i ? path[i - 1] : -1)), true);
					same([input, 'on'], at >= 0 && path.slice(at, -1).every(goesOn) && !goesOn(path[path.length - 1]), true);
					const end = path.at(-1);
					same([input, 'lands'], landingIds(tree, path.map(String)).map(Number), path.filter((id) => paths[id].at(-1) === end));
				});
			}
	const node = (id: string, parent_id: string | null): ThreadSession => ({ id, working_dir: '/w', registered_at: '', parent_id, archived: true });
	same('unknown', linePath([node('a', null)], 'x'), ['x']);
	same('unknown parent', linePath([node('a', 'gone'), node('b', 'a')], 'b'), ['a', 'b']);
	for (const ring of [[node('a', 'a')], [node('a', 'b'), node('b', 'a')], [node('a', 'c'), node('b', 'a'), node('c', 'b')]])
		for (const { id } of ring) same([ring, id], [...linePath(ring, id)].sort(), ring.map((n) => n.id));
	settle();
});

const BRIEF = '<cctui-previous-conversation session="é" id="A">\nold <words>\n</cctui-previous-conversation>';
const CONTEXT = '<cctui-session-context>\nold cwd\n</cctui-session-context>';
const text = (content: string, seq: number): AgentEvent => ({ type: 'text', content, meta: false, ts: seq, seq });
const entry = (id: string, generation: number, event: AgentEvent, injected?: string) =>
	({ entry: 'event', session_id: id, generation, event, ...(injected ? { injected } : {}) }) as unknown as ThreadEntry;

/** How a later session starts: its marker's instruction, how the brief is stored, what the owner wrote. */
interface Start {
	instruction: string | null;
	brief: 'flagged' | 'inline' | 'reply' | 'none' | 'unreadable';
	prose: string;
}
const STARTS: Start[] = [
	...(['flagged', 'inline', 'reply'] as const).flatMap((brief) => [null, 'Go é.', ' \n'].flatMap((instruction) => ['Go é.', '', 'Go é.\nAnd é.'].map((prose) => ({ instruction, brief, prose })))),
	{ instruction: null, brief: 'none', prose: 'Go é.' },
	{ instruction: null, brief: 'unreadable', prose: '' }
];

/** The stored lines of a session and what the owner should see of them. */
function session(id: string, generation: number, from: string, start: Start): { entries: ThreadEntry[]; seen: string[] } {
	const marker: ThreadEntry = { entry: 'followup_marker', generation, from, to: id, at: '2026-11-20T10:00:00Z', reason: 'cold', instruction: start.instruction };
	if (start.brief === 'unreadable') return { entries: [marker, { entry: 'unreadable', session_id: id, generation }], seen: [`to ${id}`, 'gap'] };
	const head = start.brief === 'none' ? '' : `${BRIEF}\n\n${CONTEXT}\n\n`;
	const first = {
		flagged: [entry(id, generation, text(BRIEF, 1), 'previous_sessions'), entry(id, generation, text(CONTEXT, 1), 'session_context'), ...(start.prose ? [entry(id, generation, text(`▷ User: ${start.prose}`, 1))] : [])],
		inline: [entry(id, generation, text(`▷ User: ${head}${start.prose}`, 1))],
		reply: [entry(id, generation, { type: 'reply', content: head + start.prose, ts: 1, seq: 1 })],
		none: [entry(id, generation, text(`▷ User: ${start.prose}`, 1))]
	}[start.brief];
	const later = [text(`${id} says`, 2), text(`▷ User: ${id} asks`, 3), text(`▷ User: ${CONTEXT}\n${id} again`, 4)];
	const own = start.instruction?.trim() ? start.instruction : null;
	const said = own ? [own, ...(start.prose.includes('And é.') ? ['And é.'] : [])] : [start.prose].filter(Boolean);
	return {
		entries: [marker, ...first, ...later.map((e) => entry(id, generation, e))],
		seen: [`to ${id}`, ...said, `${id} says`, `${id} asks`, `${CONTEXT}\n${id} again`]
	};
}
const ROOT = [entry('A', 1, text(`▷ User: ${BRIEF}\n\nstart`, 1)), entry('A', 1, text('A says', 2))];
const ROOT_SEEN = [`${BRIEF}\n\nstart`, 'A says'];

const build = (seg: ThreadSegment): Line[] =>
	seg.events.map((e, i) => ({ role: 'user', ts: i, key: `k${i}`, text: 'content' in e ? e.content.replace(/^▷ User: /, '') : e.type }));
const seenOf = (lines: Line[]) => lines.map((l) => (l.followup ? `to ${l.followup.to}` : l.unreadable ? 'gap' : (l.text ?? '')));

// A thread shows every session in turn: its marker, the owner's instruction once, and all that came
// after, but never the brief that repeats the session before; words the first turn has beyond the
// instruction stay. Three sessions, the second and the third each started in 29 ways. Assumed: a
// follow-up with an instruction carries a brief.
it('shows a thread once', () => {
	for (const [second, third] of rows(STARTS, 2)) {
		const [b, c] = [session('B', 2, 'A', second), session('C', 3, 'B', third)];
		const lines = threadLines(segmentsOf([...ROOT, ...b.entries, ...c.entries]), build);
		const input = [second, third];
		same(input, seenOf(lines), [...ROOT_SEEN, ...b.seen, ...c.seen]);
		same([input, 'keys'], new Set(lines.map((l) => l.key)).size, lines.length);
		const owner = [...ROOT_SEEN.map(() => null), ...b.seen.map((_, i) => (i ? 'B' : null)), ...c.seen.map((_, i) => (i ? 'C' : null))];
		same([input, 'owner'], lines.map((l) => l.sessionId ?? null), owner);
		for (const id of ['B', 'C']) same([input, id], lines.findIndex((l) => l.key === anchorFor(lines, id, 'A')), lines.findIndex((l) => l.followup?.to === id));
		same([input, 'top'], [anchorFor(lines, 'A', 'A'), anchorFor(lines, 'D', 'A'), anchorFor([], 'A', 'A')], [THREAD_START_KEY, null, null]);
	}
	settle();
});

// The server puts the files it could not carry over below the instruction, whose own paths it rewrites:
// that notice is shown, however the first turn is stored.
it('tells which files were lost', () => {
	const notice = 'These files were attached in the previous session but could not be carried over:\n- é.png';
	const instruction = 'Go é.\n\nAttached files:\n- /tmp/cctui-uploads/A/é.png\n- /tmp/cctui-uploads/A/b.txt';
	for (const brief of ['flagged', 'inline', 'reply'] as const)
		for (const [prose, extra] of [[`Go é.\n\n${notice}`, [notice]], [`Go é.\n\nAttached file:\n- b.txt\n\n${notice}`, [notice]], ['Go é.\n\nAttached file:\n- b.txt', []]] as const) {
			const lines = threadLines(segmentsOf([...ROOT, ...session('B', 2, 'A', { instruction, brief, prose }).entries]), build);
			same([brief, prose], seenOf(lines).slice(ROOT_SEEN.length, -3), ['to B', instruction, ...extra]);
		}
	settle();
});

// Pages that touch or overlap join to the whole thread, nothing twice and in order; and with only the
// newest part loaded, all of that part's later lines are there. Every two cuts, for every start.
it('joins pages', () => {
	for (const start of STARTS) {
		const all = [...ROOT, ...session('B', 2, 'A', start).entries, ...session('C', 3, 'B', STARTS[0]).entries];
		for (let from = 0; from <= all.length; from++) {
			for (let to = from; to <= all.length; to++) same([start, from, to], prependEntries(all.slice(0, to), all.slice(from)), all);
			const part = all.slice(from);
			const late = /^[A-Z] (?:says|asks)$/;
			const stored = part.flatMap((e) => (e.entry === 'event' ? [(e.event as unknown as { content: string }).content.replace('▷ User: ', '')] : []));
			same([start, from], seenOf(threadLines(segmentsOf(part), build)).filter((t) => late.test(t)), stored.filter((t) => late.test(t)));
		}
	}
	const own = [text('one', 1), text(`▷ User: ${CONTEXT}\nmine`, 2)];
	same('not a brief', stripFirstTurn(own, 'Go.'), own);
	settle();
});

// A follow-up is described alike by the stored marker, the live event and the session itself; an
// unknown reason and a blank instruction are left out, and a mark without its new session is pending.
it('describes a follow-up', () => {
	for (const reason of ['cold', 'manual', 'auto', 'inbox', null] as const)
		for (const instruction of ['Go é.', null])
			for (const children of [{ moved: 1, archived: 2 }, null]) {
				const mark: FollowupMark = { generation: 2, from: 'A', to: 'B', at: '2026-11-20T10:00:00Z', reason, instruction, children };
				same(mark, markOfEntry(markerEntry(mark) as Extract<ThreadEntry, { entry: 'followup_marker' }>), mark);
				const event = { from: 'A', to: 'B', at: mark.at, reason, instruction: instruction ?? ' ', children };
				same([mark, 'event'], markOfEvent(event as unknown as Parameters<typeof markOfEvent>[0], 2), mark);
				const metadata = { relation: 'followup', followup_reason: reason ?? 'odd', followup_instruction: instruction ?? ' ', followup_children: children };
				const s = { id: 'B', parent_id: 'A', registered_at: mark.at, metadata };
				same([mark, 'session'], markOfSession(s as unknown as SessionListItem, 2), mark);
				same([mark, 'fork'], markOfSession({ ...s, metadata: { ...metadata, relation: 'fork' } } as unknown as SessionListItem, 2), null);
				same([mark, 'line'], [mark, { ...mark, to: null }, { ...mark, pending: true }].map((k) => markerLine(k).key), ['followup:B', PENDING_MARK_KEY, PENDING_MARK_KEY]);
			}
	settle();
});
