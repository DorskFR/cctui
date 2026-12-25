import { afterAll, expect, it } from 'vitest';
import type { AgentEvent } from '@bindings/AgentEvent';
import {
	BoundedEventBuffer,
	canonUserBody,
	decodeBase64,
	isFollowupInProgress,
	KeyedListeners,
	lastMessageExcerpt,
	scheduledLaunchPatch,
	spawnOutcomeFromEnd,
	streamListPatch,
	turnIdOf,
	userMsgKey
} from './frames';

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

const words = (of: string[], max: number): string[] => (max === 0 ? [''] : ['', ...of.flatMap((c) => words(of, max - 1).map((t) => c + t))]);
const tag = (name: string, body: string) => `<${name} n="1">\n${body}\n</${name}>`;

// The line under a session is the user's words alone, without what cctui put before them unless there
// is nothing else, on one line and cut after 200 characters, counted as people see them.
it('writes the last message in one line', () => {
	const heads = [
		tag('cctui-session-context', 'c'),
		tag('previous-conversation', 'p'),
		tag('cctui-previous-sessions', tag('cctui-previous-conversation', 'x')),
		tag('cctui-children', 'c'),
		tag('cctui-held-messages', 'h'),
		tag('previous-conversation', tag('previous-conversation', 'x')),
		'<cctui-previous-conversation session="fix -> it" id="s">\np\n</cctui-previous-conversation>'
	];
	for (const text of words(['a', ' ', '\n'], 4))
		for (const before of [[], [heads[0]], [heads[1]], [heads[0], heads[1]], ...heads.slice(2).map((h) => [h])])
			for (const mark of ['', '▷ User: ']) {
				const line = (text.match(/a+/g) ?? []).join(' ');
				const all = [...before, text].join('\n\n').split(/\s+/).filter((w) => w !== '').join(' ');
				same([before.length, text, mark], lastMessageExcerpt(mark + [...before, text].join('\n\n')), line || all);
			}
	for (const sign of ['x', 'é', '😀'])
		for (const n of [199, 200, 201, 400]) same([sign, n], lastMessageExcerpt(sign.repeat(n)), n > 200 ? `${sign.repeat(200)}…` : sign.repeat(n));
	for (const name of ['cctui-peer-message', 'cross-session-message', 'agent-message', 'cctui-room'])
		same(name, lastMessageExcerpt(`▷ User: ${heads[0]}\n\n${tag(name, 'tests\npass')}`), 'tests pass');
	same('another tag', lastMessageExcerpt('<b>x</b> y'), '<b>x</b> y');
	settle();
});

// Only the user's own words change that line: a reply, or a text marked as the user's, but never an
// annotation, a marker or a queue note. Every kind of event.
it('knows whose words count', () => {
	for (const type of ['text', 'reply', 'tool_call', 'turn_end', 'compact_summary'])
		for (const content of ['▷ User: hi', 'hi'])
			for (const kind of [undefined, null, 'thinking', 'turn_annotation', 'system_marker', 'queue_op'])
				for (const turn_id of [undefined, null, '', 't']) {
					const ev = { type, content, kind, ts: 1000, turn_id } as unknown as AgentEvent;
					const own = type === 'reply' || (type === 'text' && content !== 'hi');
					const noted = type === 'text' && ['turn_annotation', 'system_marker', 'queue_op'].includes(kind ?? '');
					same(ev, streamListPatch('s', ev), own && !noted ? { session_id: 's', last_message_text: 'hi', last_message_at: '1970-01-01T00:00:01.000Z' } : null);
					same(ev, userMsgKey(ev), !own ? null : type === 'reply' ? content : 'hi');
					same(ev, turnIdOf(ev), turn_id || null);
				}
	settle();
});

// Two copies of one message are the same whatever their blanks, empty lines and the folders of the
// attached files. Every text of up to three lines of eight.
it('recognises a message in another shape', () => {
	const lines: [string, string | null][] = [['a', 'a'], ['  a ', 'a'], ['', null], [' ', null], ['- /x/y.png', '- y.png'], ['-  C:\\z\\y.png ', '- y.png'], ['-', '-'], ['- /x/', '-']];
	const walk = (list: typeof lines) => {
		const text = list.map(([l]) => l).join('\n');
		same(text, canonUserBody(text), list.flatMap(([, l]) => (l === null ? [] : [l])).join('\n'));
		if (list.length < 3) for (const l of lines) walk([...list, l]);
	};
	walk([]);
	settle();
});

// Every event once, the oldest dropped when there are too many or they are too long, the newest never;
// one that was dropped may come again. All rows of up to five of four events, for four limits.
it('keeps the newest events', () => {
	const pool = ['a', 'b', 'c', 'd'.repeat(30)].map((content) => ({ type: 'reply', content, ts: 1 }) as AgentEvent);
	const size = (e: AgentEvent) => JSON.stringify(e).length;
	const walk = (list: AgentEvent[]) => {
		for (const [chars, events] of [[1e6, 100], [1e6, 2], [100, 100], [1, 1]]) {
			const buffer = new BoundedEventBuffer(chars, events);
			let want: AgentEvent[] = [];
			for (const e of list) {
				const fresh = !want.includes(e);
				same([chars, events], buffer.push({ ...e }), fresh);
				if (fresh) want.push(e);
				while (want.length > 1 && (want.length > events || want.reduce((n, x) => n + size(x), 0) > chars)) want = want.slice(1);
			}
			same([chars, events, list], [buffer.list(), buffer.size], [want, want.length]);
			buffer.clear();
			same('cleared', [buffer.size, pool.map((e) => buffer.push(e))], [0, [true, true, true, true]]);
		}
		if (list.length < 5) for (const e of pool) walk([...list, e]);
	};
	walk([]);
	settle();
});

// A listener hears its own key while it is on. Every history of five steps with two listeners on two keys.
it('tells the listeners', () => {
	const steps = ['on a1', 'on a2', 'on b1', 'off a1', 'off a2', 'off b1', 'tell a', 'tell b'];
	for (let n = 0; n < steps.length ** 5; n++) {
		const listeners = new KeyedListeners<string>();
		const off = new Map<string, () => void>();
		const heard: string[] = [];
		const want: string[] = [];
		for (let i = 0, rest = n; i < 5; i++, rest = Math.floor(rest / steps.length)) {
			const [what, who] = steps[rest % steps.length].split(' ');
			if (what === 'on' && !off.has(who)) off.set(who, listeners.add(who[0], (v) => heard.push(who + v)));
			if (what === 'off') {
				off.get(who)?.();
				off.delete(who);
			}
			if (what !== 'tell') continue;
			want.push(...[...off.keys()].filter((k) => k[0] === who).map((k) => `${k}${i}`));
			listeners.emit(who, `${i}`);
		}
		cases++;
		if (heard.join() !== want.join()) same(n, heard, want);
		if (['a', 'b'].some((k) => listeners.has(k) !== [...off.keys()].some((x) => x[0] === k))) same(n, 'has', 'the listeners there are');
	}
	settle();
});

// The small answers: a planned launch, a spawn that ended, a refused send, and bytes.
it('reads the small frames', () => {
	const launch = (state: string, extra = {}) => scheduledLaunchPatch({ draft_id: 'd', state, ...extra } as Parameters<typeof scheduledLaunchPatch>[0]);
	same('scheduled', launch('scheduled', { launch_at: 'x' }), { session_id: 'd', launch_at: 'x', launch_error: null });
	same('no time', launch('scheduled'), { session_id: 'd', launch_at: null, launch_error: null });
	same('cancelled', launch('cancelled', { launch_at: 'x' }), { session_id: 'd', launch_at: null, launch_error: null });
	for (const state of ['failed', 'dead'])
		for (const last_error of ['why', undefined]) same([state, last_error], launch(state, { last_error }), { session_id: 'd', launch_error: last_error ?? null });
	same('launched', launch('launched'), null);
	for (const reason of [null, 'completed', 'killed', 'crashed', 'spawn_failed', 'resume_failed'] as const)
		for (const detail of [null, 'why'])
			same([reason, detail], spawnOutcomeFromEnd(reason, detail), reason === 'spawn_failed' || reason === 'resume_failed' ? { ok: false, error: detail ?? reason } : { ok: true });
	for (const [error, busy] of [[null, false], [undefined, false], ['', false], ['x', false], ['409: A follow-up of this session is in progress', true]] as const) same(error, isFollowupInProgress(error), busy);
	const bytes = Uint8Array.from({ length: 256 }, (_, i) => i);
	same('bytes', [...decodeBase64(Buffer.from(bytes).toString('base64'))], [...bytes]);
	settle();
});
