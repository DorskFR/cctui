// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AgentEvent } from '@bindings/AgentEvent';
import type { SessionListItem } from '@bindings/SessionListItem';
import { m } from '#lib/paraglide/messages.js';
import pane from '../ConversationPane.svelte?raw';

type Machine = { machine_id: string; connected: boolean };
const machines = vi.hoisted(() => ({ data: undefined as Machine[] | undefined }));
vi.mock('#lib/queries/index.ts', () => ({
	useMachineResources: (enabled: () => boolean) => ({
		get data() {
			return enabled() ? machines.data : undefined;
		}
	})
}));

import SilentStartNote from './SilentStartNote.svelte';

const START = Date.parse('2026-12-25T10:00:00Z');
const AT_START = new Date(START).toISOString();

const started = (over: Partial<SessionListItem> = {}) =>
	({
		id: 's1',
		machine_id: 'm1',
		status: 'active',
		origin: 'fleet',
		bucket: 'done',
		hibernated: false,
		metadata: { first_prompt: true },
		registered_at: AT_START,
		...over
	}) as SessionListItem;

const text = (content: string, over: Record<string, unknown> = {}) =>
	({ type: 'text', content, meta: false, ts: START + 1, seq: 1, ...over }) as AgentEvent;

type Props = {
	session: SessionListItem;
	events: AgentEvent[];
	loaded: boolean;
	asked: boolean;
	onopenterminal?: () => void;
};

let comp: ReturnType<typeof mount> | null = null;

beforeEach(() => {
	vi.useFakeTimers();
	vi.setSystemTime(START);
	machines.data = [{ machine_id: 'm1', connected: true }];
});

afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	vi.useRealTimers();
});

const note = () => document.querySelector<HTMLElement>('[data-testid="silent-start"]');

function wait(ms: number) {
	vi.advanceTimersByTime(ms);
	flushSync();
}

function show(over: Partial<Props> = {}): Props {
	const props: Props = $state({
		session: started(),
		events: [],
		loaded: true,
		asked: false,
		onopenterminal: undefined,
		...over
	});
	comp = mount(SilentStartNote, { target: document.body, props });
	flushSync();
	return props;
}

describe('SilentStartNote', () => {
	it('comes a minute after the start, not before', () => {
		show();
		wait(50_000);
		expect(note()).toBeNull();
		wait(15_000);
		expect(note()?.textContent).toContain(m.conversation_silent_start());
	});

	it('opens the terminal, and has no button without one', () => {
		const onopenterminal = vi.fn();
		const props = show({ onopenterminal });
		wait(65_000);
		note()?.querySelector('button')?.click();
		expect(onopenterminal).toHaveBeenCalledOnce();
		props.onopenterminal = undefined;
		flushSync();
		expect(note()).not.toBeNull();
		expect(note()?.querySelector('button')).toBeNull();
	});

	it('goes with the first line of the session', () => {
		const props = show();
		wait(65_000);
		expect(note()).not.toBeNull();
		props.events = [text('On it.')];
		flushSync();
		expect(note()).toBeNull();
	});

	it('stays for a message the user sends and for a marker of cctui', () => {
		show({
			events: [
				{ type: 'reply', content: 'hello?', ts: START + 2, seq: 2 } as AgentEvent,
				text('cctui MCP server not connected', { kind: 'system_marker', meta: true })
			]
		});
		wait(65_000);
		expect(note()).not.toBeNull();
	});

	it('comes for a worker that is only listed as busy', () => {
		show({ session: started({ bucket: 'working' }) });
		wait(65_000);
		expect(note()).not.toBeNull();
	});

	const quiet: [string, Partial<Props>][] = [
		['a session started without a prompt', { session: started({ metadata: {} }) }],
		['a session without metadata', { session: started({ metadata: null }) }],
		['an adopted session', { session: started({ origin: 'foreign' }) }],
		['a resumed session with its earlier lines', { events: [text('Done.')] }],
		[
			'a slow first answer: the prompt is in the transcript',
			{ session: started({ bucket: 'working' }), events: [text('fix the login bug')] }
		],
		['a session that has run a tool', { session: started({ last_tool_at: AT_START }) }],
		['a last message in the list', { session: started({ last_message_at: AT_START }) }],
		['an open question', { asked: true }],
		['a session that waits for input', { session: started({ attention: 'needs_input' }) }],
		['a draft', { session: started({ status: 'draft' }) }],
		['a queued launch', { session: started({ status: 'queued' }) }],
		['an archived session', { session: started({ status: 'archived' }) }],
		['an ended session', { session: started({ ended_at: AT_START }) }],
		['a worker that exited', { session: started({ hibernated: true }) }],
		['a session that has not registered', { session: started({ registered_at: null }) }],
		['a transcript that is not here yet', { loaded: false }]
	];
	it.each(quiet)('says nothing about %s', (_name, over) => {
		show(over);
		wait(10 * 60_000);
		expect(note()).toBeNull();
	});

	const elsewhere: [string, Machine[] | undefined][] = [
		['away', [{ machine_id: 'm1', connected: false }]],
		['unknown', [{ machine_id: 'm2', connected: true }]],
		['not loaded', undefined]
	];
	it.each(elsewhere)('says nothing while the machine is %s', (_name, data) => {
		machines.data = data;
		show();
		wait(10 * 60_000);
		expect(note()).toBeNull();
	});

	it('is in the conversation, with every known question and the unfiltered transcript', () => {
		const at = pane.indexOf('<SilentStartNote');
		expect(at).toBeGreaterThan(pane.indexOf('{#snippet tail()}'));
		const tag = pane.slice(at, pane.indexOf('/>', at));
		expect(tag).toContain('events={p.events}');
		expect(tag).toContain('asked={signInUrl !== null || openPromptCount(stream, lines) > 0}');
		expect(tag).toContain('loaded={p.history.data !== undefined && !p.history.isFetching}');
	});
});
