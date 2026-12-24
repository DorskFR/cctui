import { afterAll, expect, it } from 'vitest';
import type { ThreadSession } from '@bindings/ThreadSession';
import { threadEntries } from './thread';

type Source = Parameters<typeof threadEntries>[0];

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

const FALLBACK = { previous: 'before', next: 'after' };
const node = (i: number, parent_id: string | null, name: string | null = `n${i}`): ThreadSession =>
	({ id: `${i}`, name, working_dir: `/w${i}`, registered_at: `t${i}`, parent_id });
const source = (id: string, extra: object = {}): Source =>
	({ id, name: null, working_dir: '/own', parent_id: null, metadata: null, registered_at: 'now', ...extra }) as Source;

/** Every tree of `size` sessions in reading order: each follows the one before or one of its ancestors. */
const trees = (size: number): number[][] =>
	size === 1 ? [[-1]] : trees(size - 1).flatMap((up) => {
		const line = [];
		for (let at = up.length - 1; at >= 0; at = up[at]) line.push(at);
		return line.map((p) => [...up, p]);
	});

/** The tree drawn from its root down: a lone follow-up goes on in the same column, several branch off. */
function draw(up: number[], at: number, column: string, out: string[]): string[] {
	const next = up.flatMap((p, i) => (p === at ? [i] : []));
	next.forEach((i, k) => {
		const last = k === next.length - 1;
		out[i] = column + (next.length === 1 ? '' : last ? '└─ ' : '├─ ');
		draw(up, i, column + (next.length === 1 ? '' : last ? '   ' : '│  '), out);
	});
	return out;
}

// A thread lists its sessions in the order given, the open one marked, as a tree once it forks.
// Every tree of two to six sessions, from each of them; a root whose own parent is unknown is a root.
it('draws the thread', () => {
	for (let size = 2; size <= 6; size++)
		for (const up of trees(size)) {
			const thread = up.map((p, i) => node(i, p < 0 ? 'gone' : `${p}`));
			const lines = draw(up, 0, '', ['']);
			for (const open of up.keys())
				same([up, open], threadEntries(source(`${open}`), thread, FALLBACK),
					thread.map((t, i) => ({ id: t.id, title: t.name, at: t.registered_at, current: i === open, tree: lines[i], label: t.name })));
		}
	settle();
});

// A session without a name goes by its directory, and labels never repeat: a session whose name is
// taken by one before it gets a number behind the name. Every list of two or three of six names, some
// ending in such a number.
it('labels the thread', () => {
	const names = ['a', 'b', 'a (2)', 'a (3)', '', null];
	for (const x of names)
		for (const y of names)
			for (const z of [undefined, ...names]) {
				const thread = [x, y, ...(z === undefined ? [] : [z])].map((n, i) => ({ ...node(i, null, n), working_dir: '/w' }));
				const got = threadEntries(source('0'), thread, FALLBACK);
				const titles = thread.map((t) => t.name || '/w');
				same(thread, got.map((e) => e.title), titles);
				const labels = got.map((e) => e.label);
				const fits = titles.map((t, i) => {
					const taken = labels.slice(0, i).includes(t);
					return taken ? labels[i].startsWith(t) && /^ \(\d+\)$/.test(labels[i].slice(t.length)) : labels[i] === t;
				});
				same(thread, fits, titles.map(() => true));
				same(thread, new Set(got.map((e) => e.label)).size, got.length);
			}
	settle();
});

// Until the thread is there, or when it does not hold the session, the session's own links stand in:
// what it follows up on, itself, what follows it; without links there is no thread.
it('falls back to its own links', () => {
	const stranger = [node(1, null), node(2, '1')];
	for (const thread of [undefined, [], [node(0, null)], stranger, { sessions: [] } as unknown as ThreadSession[]])
		for (const relation of [undefined, 'followup', 'fork'])
			for (const parent_id of [null, 'p'])
				for (const next_session_id of [undefined, null, 'n'])
					for (const name of [null, 'own', 'after'])
						for (const registered_at of ['now', undefined]) {
							const s = source('0', { parent_id, metadata: { relation }, next_session_id, name, registered_at });
							const before = relation === 'followup' && parent_id === 'p';
							const link = (id: string, title: string, label = title) => ({ id, title, at: null, current: false, tree: '', label });
							const title = name ?? '/own';
							const place = before ? 3 : 2;
							same([thread, s], threadEntries(s, thread, FALLBACK), before || next_session_id ? [
								...(before ? [link('p', 'before')] : []),
								{ id: '0', title, at: registered_at ?? null, current: true, tree: '', label: title },
								...(next_session_id ? [link('n', 'after', name === 'after' ? `after (${place})` : 'after')] : [])
							] : []);
						}
	settle();
});
