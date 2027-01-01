// @vitest-environment happy-dom
import { flushSync } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { SessionListItem } from '@bindings/SessionListItem';
import { setCapabilitiesForTest } from '#lib/features.svelte.ts';
import { ws } from '#lib/ws.svelte.ts';
import { PaneModel, TURN_LOST_MS, type PaneInputs } from './paneModel.svelte';
import pane from '../ConversationPane.svelte?raw';

// Real query hooks evaluate their key thunks while the model's fields initialise.
const { idle, eager } = vi.hoisted(() => {
	const idle = () => ({ data: undefined, isLoading: false });
	const eager = (...thunks: unknown[]) => {
		for (const t of thunks) if (typeof t === 'function') t();
		return idle();
	};
	return { idle, eager };
});

vi.mock('@tanstack/svelte-query', () => ({
	useQueryClient: () => ({ invalidateQueries: vi.fn(), setQueryData: vi.fn() })
}));

vi.mock('#lib/queries/index.ts', () => {
	const pending = () => new Promise(() => {});
	return {
		CONVERSATION_FETCH_LIMIT: 1000,
		endpoints: new Proxy({}, { get: () => pending }),
		qk: new Proxy({}, { get: () => (...args: unknown[]) => ['k', ...args] }),
		useConversation: eager,
		useHarnesses: idle,
		useHarnessModels: idle,
		useLabels: idle,
		useMachines: eager,
		useMe: idle,
		usePlugins: idle,
		useVoiceConfig: idle,
		useBookmarks: idle,
		useBookmarkActions: () => ({ create: vi.fn(), update: vi.fn(), remove: vi.fn() }),
		useMessagePins: idle,
		useMessagePinActions: () => ({ pin: vi.fn(), unpin: vi.fn() }),
		useSessionActions: () => ({})
	};
});

vi.mock('#lib/queries/scheduled.ts', () => ({
	useScheduledMessages: eager,
	scheduledTurns: () => new Map()
}));

const session = (over: Partial<SessionListItem> = {}) =>
	({ id: 's1', status: 'active', adapter_id: 'claude-code', machine_id: 'm1', labels: [], ...over }) as unknown as SessionListItem;

let stop: (() => void) | undefined;
afterEach(() => {
	stop?.();
	stop = undefined;
	setCapabilitiesForTest(null);
});

function build(initial: { highlight?: string[]; focusSeq?: number | null } = {}) {
	const props = $state({
		opened: session(),
		highlight: initial.highlight ?? [],
		focusSeq: initial.focusSeq ?? null
	});
	const inputs: PaneInputs = {
		get opened() {
			return props.opened;
		},
		get highlight() {
			return props.highlight;
		},
		get focusSeq() {
			return props.focusSeq;
		},
		chrome: 'drawer'
	};
	const spies = { reset: vi.fn(), unstick: vi.fn(), openBar: vi.fn() };
	let p!: PaneModel;
	stop = $effect.root(() => {
		p = new PaneModel(inputs);
		p.scroll.resetForSession = spies.reset;
		p.scroll.unstick = spies.unstick;
		p.search.openBar = spies.openBar;
	});
	flushSync();
	return { props, spies, pane: p };
}

describe('pane model construction', () => {
	it('builds and reads its derived props the way the pane hands them over', () => {
		let p!: PaneModel;
		stop = $effect.root(() => {
			p = new PaneModel({
				get opened() {
					return session();
				},
				get highlight() {
					return [];
				},
				get focusSeq() {
					return null;
				},
				get chrome() {
					return 'drawer' as const;
				}
			});
		});
		flushSync();
		expect(p.id).toBe('s1');
		expect(p.session.id).toBe('s1');
		expect(p.archived).toBe(false);
		expect(p.viewKey).toBe('s1');
	});
});

describe('a turn that ends without saying so', () => {
	const row = (bucket: 'working' | 'done') => session({ bucket } as Partial<SessionListItem>);
	const wait = (ms: number) => {
		vi.advanceTimersByTime(ms);
		flushSync();
	};
	function midTurn() {
		vi.useFakeTimers();
		const { props, pane } = build();
		props.opened = row('working');
		pane.stream.working = true;
		flushSync();
		return { props, pane };
	}
	afterEach(() => vi.useRealTimers());

	it('is over once the list has said so for a while and nothing came', () => {
		const { props, pane } = midTurn();
		wait(TURN_LOST_MS * 4);
		expect(pane.stream.working).toBe(true);
		props.opened = row('done');
		flushSync();
		wait(TURN_LOST_MS - 1);
		expect(pane.stream.working).toBe(true);
		wait(1);
		expect(pane.stream.working).toBe(false);
	});

	it('goes on while something comes, and while a message is on its way', () => {
		const { props, pane } = midTurn();
		props.opened = row('done');
		flushSync();
		wait(TURN_LOST_MS - 1);
		pane.stream.lastAgentAt = 5;
		flushSync();
		wait(TURN_LOST_MS - 1);
		expect(pane.stream.working).toBe(true);
		pane.stream.pendingReplies = new Set([1]);
		flushSync();
		wait(TURN_LOST_MS * 4);
		expect(pane.stream.working).toBe(true);
		pane.stream.pendingReplies = new Set();
		flushSync();
		wait(TURN_LOST_MS);
		expect(pane.stream.working).toBe(false);
	});
});

describe('a page opened in the middle of a turn', () => {
	const row = (bucket: 'working' | 'done') => session({ bucket } as Partial<SessionListItem>);

	it('works from the start', () => {
		const { props, pane } = build();
		expect(pane.stream.working).toBe(false);
		props.opened = row('working');
		flushSync();
		expect(pane.stream.working).toBe(true);
		const leave = pane.stream.subscribe('s1');
		flushSync();
		expect(pane.stream.working).toBe(true);
		leave();
	});

	it('believes the events once one has come', () => {
		const { props, pane } = build();
		pane.stream.live = [{ type: 'turn_end', ts: 1 } as unknown as (typeof pane.stream.live)[number]];
		props.opened = row('working');
		flushSync();
		expect(pane.stream.working).toBe(false);
	});
});

describe('pane effects track only the props they read', () => {
	it('does not reset the scroll when the list hands over a fresh copy of the same session', () => {
		const { props, spies } = build();
		expect(spies.reset).toHaveBeenCalledTimes(1);
		props.opened = session({ attention: 'needs_input' } as Partial<SessionListItem>);
		flushSync();
		expect(spies.reset).toHaveBeenCalledTimes(1);
		expect(spies.unstick).not.toHaveBeenCalled();
	});

	it('still follows a change of the search hit', () => {
		const { props, spies } = build();
		props.focusSeq = 7;
		flushSync();
		expect(spies.unstick).toHaveBeenCalledTimes(1);
	});

	it('does not re-seed the find bar on a fresh copy of the same session', () => {
		setCapabilitiesForTest({ features: ['transcript_search'], switchable: ['transcript_search'] });
		const { props, spies } = build({ highlight: ['needle'] });
		expect(spies.openBar).toHaveBeenCalledTimes(1);
		expect(spies.openBar).toHaveBeenCalledWith('needle');
		props.opened = session({ status: 'inactive' });
		flushSync();
		expect(spies.openBar).toHaveBeenCalledTimes(1);
	});

	it('opens a source kept beside its follow-up instead of the follow-up it swapped to', () => {
		const { props, spies, pane: p } = build();
		p.line.supersede(
			{
				followup_id: 'f1',
				from: 's1',
				to: 's2',
				reason: 'cold',
				instruction: '',
				archived: false,
				archive_error: null,
				at: '2026-12-02T23:47:00Z'
			},
			{ session: props.opened, events: [], complete: true }
		);
		props.opened = session({ id: 's2' });
		flushSync();
		expect(p.id).toBe('s2');
		expect(spies.reset).toHaveBeenCalledTimes(1);
		props.opened = session();
		flushSync();
		expect(p.id).toBe('s1');
		expect(p.session.id).toBe('s1');
		expect(spies.reset).toHaveBeenCalledTimes(2);
	});

	it('is handed one getter per prop by the pane', () => {
		expect(pane).toContain('const p = new PaneModel({\n\t\tget opened() {');
		expect(pane).toContain('get focusSeq() {');
		expect(pane).toContain('get highlight() {');
	});
});

describe('a message begun in a session the pane has left', () => {
	it('goes to that session, one of the shown session as ever', () => {
		const { props, pane } = build();
		const shown = vi.spyOn(pane.stream, 'sendBody').mockReturnValue(undefined);
		const tracked = vi.spyOn(ws, 'trackedSend').mockReturnValue(true);
		pane.sendFrom('s1', 'here');
		expect(shown).toHaveBeenCalledWith('here', undefined, undefined);
		expect(tracked).not.toHaveBeenCalled();
		props.opened = session({ id: 's2' });
		flushSync();
		pane.sendFrom('s1', 'with a picture', false, 'never');
		expect(shown).toHaveBeenCalledTimes(1);
		expect(tracked.mock.calls.map((c) => [c[0], c[1], c[6]])).toEqual([['s1', 'with a picture', 'never']]);
		expect(ws.bufferedEvents('s1').at(-1)).toMatchObject({ type: 'reply', content: 'with a picture' });
		expect(ws.bufferedEvents('s2')).toEqual([]);
		tracked.mockRestore();
	});
});
