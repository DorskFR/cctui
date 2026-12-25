// @vitest-environment happy-dom
import { QueryClient } from '@tanstack/svelte-query';
import { flushSync } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AgentEvent } from '@bindings/AgentEvent';
import { addToMessage, composerKey, drafts } from '#lib/drafts.ts';
import { endpoints, qk } from '#lib/queries/index.ts';
import { ws } from '#lib/ws.svelte.ts';
import { mergeEventSources } from './format';
import { buildLines, type LineBuildCtx } from './lines';
import { ConversationStream, mergeLiveEvent } from './stream.svelte';

const prompt = (words: string) =>
	`<cctui-session-context voice="spoken">\nThe user spoke this message aloud.\n</cctui-session-context>\n\n${words}`;
const frame = (msg: Record<string, unknown>) =>
	(ws as unknown as { onFrame(raw: string): void }).onFrame(JSON.stringify(msg));

const ctx: LineBuildCtx = {
	visible: (c: string) => c !== 'context',
	renderMarkdown: (s: string) => s,
	renderCode: (s: string) => s,
	prettyJson: false,
	prettyDiff: false,
	scheduledTurns: new Map(),
	renderKey: ''
} as unknown as LineBuildCtx;

const cache = new QueryClient();
ws.bindQueryClient(cache);

/** A pane on one session, with the history it has read. */
function pane(sid: string, stored: AgentEvent[] = []) {
	let history: AgentEvent[] = $state.raw(stored);
	const store = (events: AgentEvent[]) => {
		history = events;
		cache.setQueryData(qk.conversation(sid), events);
	};
	store(stored);
	const stream = new ConversationStream({
		id: () => sid,
		archived: () => false,
		historyData: () => history,
		pin: () => {},
		invalidateConversation: () => {},
		invalidateSessions: () => {},
		mergeIntoCache: (_, ev) => store(mergeLiveEvent(history, ev) ?? history)
	});
	const stop = $effect.root(() => {
		$effect(() => {
			void stream.resubTick;
			return stream.subscribe(sid);
		});
	});
	flushSync();
	open.push(stop);
	return {
		stream,
		close: stop,
		read: (events: AgentEvent[]) => {
			store(events);
			return stream.restoreUnsent(events);
		},
		/** The user's messages as they stand there. */
		said: () => {
			flushSync();
			return buildLines(mergeEventSources(history, [], stream.live), ctx, {
				pending: stream.pendingReplies,
				handed: stream.handedReplies,
				failed: stream.failedReplies,
				retrying: stream.retryingReplies
			})
				.filter((l) => l.role === 'user')
				.map((l) => `${l.text}${l.pending ? ' (sending)' : ''}`);
		}
	};
}

const row = (words: string, seq: number, turn_id: string | null, ts = seq): AgentEvent => ({
	type: 'text',
	content: `▷ User: ${prompt(words)}`,
	meta: false,
	ts,
	seq,
	turn_id
});
const answer = (seq: number): AgentEvent => ({ type: 'text', content: `Answer ${seq}.`, meta: false, ts: seq, seq });
const arrives = (session_id: string, data: AgentEvent) => frame({ type: 'stream', session_id, data });

const open: (() => void)[] = [];
let n = 0;
let [A, B, turn] = ['', '', ''];
const hand = (words: string, over: { session_id?: string; turn_id?: string; instruction?: boolean } = {}) =>
	ws.spokenHanded({ session_id: A, turn_id: turn, text: prompt(words), ...over });

beforeEach(() => {
	n++;
	[A, B, turn] = [`a${n}`, `b${n}`, `turn-${n}`];
	localStorage.clear();
	vi.spyOn(endpoints, 'userActions').mockResolvedValue({ items: [] } as never);
});
afterEach(() => {
	for (const stop of open.splice(0)) stop();
	vi.useRealTimers();
	vi.restoreAllMocks();
});

describe('a spoken message in its conversation', () => {
	it('stands there once it has left, and its stored row takes its place', () => {
		const p = pane(A, [answer(10)]);
		hand('water the plants');
		expect(p.said()).toEqual(['water the plants (sending)']);
		expect(p.stream.working).toBe(true);
		ws.spokenArrived(turn, A);
		expect(p.said()).toEqual(['water the plants']);
		arrives(A, row('water the plants', 11, turn));
		expect(p.said()).toEqual(['water the plants']);
		expect(ws.bufferedEvents(A).filter((e) => e.type === 'reply')).toEqual([]);
		p.stream.resubTick++;
		expect(p.said()).toEqual(['water the plants']);
	});

	it('is shown last, before what the agent says next', () => {
		const p = pane(A, [answer(10)]);
		hand('go');
		arrives(A, answer(12));
		const kinds = mergeEventSources([answer(10), answer(12)], [], p.stream.live).map((e) => e.type);
		expect(kinds).toEqual(['text', 'reply', 'text']);
	});

	it('is told again by the next connection without a second one', () => {
		const p = pane(A, [answer(10)]);
		hand('go');
		hand('go');
		expect(p.said()).toEqual(['go (sending)']);
		arrives(A, row('go', 11, turn));
		hand('go');
		expect(p.said()).toEqual(['go']);
	});

	it('whose row was there first gets no echo', () => {
		const p = pane(A, [answer(10)]);
		arrives(A, row('go', 11, turn));
		hand('go');
		expect(p.said()).toEqual(['go']);
		expect(ws.bufferedEvents(A).filter((e) => e.type === 'reply')).toEqual([]);
	});

	it('goes to the session it was for, which may be opened later', () => {
		const p = pane(A, [answer(10)]);
		hand('for the other', { session_id: B });
		expect(p.said()).toEqual([]);
		expect(pane(B, [answer(10)]).said()).toEqual(['for the other (sending)']);
	});

	it('leaves no echo for later when its row came while nobody looked', () => {
		hand('go', { session_id: B });
		expect(ws.subscriberCount(B)).toBe(1);
		arrives(B, row('go', 11, turn));
		expect(ws.subscriberCount(B)).toBe(0);
		expect(pane(B, [answer(500)]).said()).toEqual([]);
	});

	it('and its row in a history read later are one', async () => {
		hand('go', { session_id: B });
		const p = pane(B);
		await p.read([row('go', 11, turn), answer(12)]);
		expect(p.said()).toEqual(['go']);
		await p.read([answer(12), answer(13)]);
		expect(p.said()).toEqual([]);
	});

	it.each([
		['without its turn', null],
		['with the turn of another message', 'typed']
	])('is not doubled by a row %s', (_, turn_id) => {
		const p = pane(A, [answer(10)]);
		hand('go');
		arrives(A, row('go', 11, turn_id));
		expect(p.said()).toEqual(['go']);
	});

	it('is known in a row that cctui wrapped more around', () => {
		const p = pane(A, [answer(10)]);
		hand('go');
		const held = row('go', 11, null);
		if (held.type === 'text')
			held.content = held.content.replace('\n\ngo', '\n\n<cctui-held-messages>\nCI is green\n</cctui-held-messages>\n\ngo');
		arrives(A, held);
		expect(p.said()).toEqual(['go']);
	});

	it('can neither be edited nor taken back while it is on its way', () => {
		const p = pane(A, [answer(10)]);
		hand('go');
		const [ln] = buildLines(p.stream.live, ctx, {
			pending: p.stream.pendingReplies,
			handed: p.stream.handedReplies,
			failed: new Map(),
			retrying: new Map()
		});
		expect(ln).toMatchObject({ pending: true, handed: true });
	});
});

describe('a spoken message whose session is followed up', () => {
	const followed = () =>
		frame({ type: 'session_superseded', followup_id: 'f', from: A, to: B, reason: 'auto', instruction: '', at: '' });

	it('moves to the session that goes on', () => {
		const [from, to] = [pane(A, [answer(10)]), pane(B)];
		hand('go');
		followed();
		expect([from.said(), to.said()]).toEqual([[], ['go (sending)']]);
		arrives(B, row('go', 21, turn));
		ws.spokenArrived(turn, B);
		expect(ws.bufferedEvents(B).filter((e) => e.type === 'reply')).toEqual([]);
	});

	it('moves where its machine says that it has it', () => {
		const [from, to] = [pane(A, [answer(10)]), pane(B)];
		hand('go');
		ws.spokenArrived(turn, B);
		expect([from.said(), to.said()]).toEqual([[], ['go']]);
	});

	it('is gone once the follow-up has it as its instruction', () => {
		const [from, to] = [pane(A, [answer(10)]), pane(B)];
		hand('go', { instruction: true });
		expect(from.said()).toEqual(['go (sending)']);
		followed();
		hand('go', { instruction: true });
		expect([from.said(), to.said()]).toEqual([[], []]);
	});
});

describe('a spoken message given up', () => {
	const notice = (words: string) =>
		frame({
			type: 'notification',
			notification: { collapse_key: `voice_undelivered:${turn}`, session_id: A, body: words }
		});

	it('leaves the conversation, as its words are in the message field', () => {
		const p = pane(A, [answer(10), { type: 'turn_end', ts: 11, seq: 11 }]);
		hand('go');
		expect(ws.spokenLost(turn, A, 'go')).toBe(true);
		expect(p.said()).toEqual([]);
		expect(p.stream.working).toBe(false);
		hand('go');
		expect(p.said()).toEqual([]);
	});

	it('leaves it after the call, too', () => {
		const p = pane(A, [answer(10)]);
		const returned = vi.fn();
		open.push(ws.onWordsReturned(returned));
		hand('go');
		notice('go');
		expect(p.said()).toEqual([]);
		expect(returned).toHaveBeenCalledExactlyOnceWith(A);
	});

	it.each([
		['alone', '', 'go', ''],
		['below a draft', 'half a thought', 'half a thought\n\ngo', 'half a thought']
	])('and arrived late takes its words out of the field again: %s', (_, draft, field, left) => {
		const p = pane(A, [answer(10)]);
		drafts.set(composerKey(A), draft);
		hand('go');
		ws.spokenLost(turn, A, 'go');
		addToMessage(A, 'go');
		notice('go');
		expect(drafts.get(composerKey(A))).toBe(field);
		arrives(A, row('go', 11, turn));
		expect(p.said()).toEqual(['go']);
		expect(drafts.get(composerKey(A))).toBe(left);
	});

	it('and arrived late leaves words that were changed', () => {
		pane(A, [answer(10)]);
		ws.spokenLost(turn, A, 'go');
		addToMessage(A, 'go');
		drafts.set(composerKey(A), 'go home');
		arrives(A, row('go', 11, turn));
		expect(drafts.get(composerKey(A))).toBe('go home');
	});

	it('is watched for with its conversation closed, and found when it is opened after a reload', async () => {
		vi.useFakeTimers();
		ws.spokenLost(turn, A, 'go');
		addToMessage(A, 'go');
		expect(ws.subscriberCount(A)).toBe(1);
		vi.advanceTimersByTime(15 * 60_000);
		expect(ws.subscriberCount(A)).toBe(0);
		await pane(A).read([row('go', 11, turn)]);
		expect(drafts.get(composerKey(A))).toBe('');
	});

	it('is not given back once its row is there', () => {
		const p = pane(A, [answer(10)]);
		hand('go');
		arrives(A, row('go', 11, turn));
		expect(ws.spokenLost(turn, A, 'go')).toBe(false);
		expect(p.said()).toEqual(['go']);
	});
});
