// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AgentEvent } from '@bindings/AgentEvent';
import type { SessionListItem } from '@bindings/SessionListItem';
import { attachmentStore } from '#lib/attachmentStore.ts';
import Host from './QuickReplies.host.test.svelte';
import { closingProse, type QuickReplyInputs } from './quickReplies.svelte';
import type { ScrollController } from './scroll.svelte';

const postFollowup = vi.hoisted(() => vi.fn());

vi.mock('#lib/queries/index.ts', async (importOriginal) => {
	const orig = await importOriginal<typeof import('#lib/queries/index.ts')>();
	const empty = () => ({ data: undefined });
	return {
		...orig,
		endpoints: { ...orig.endpoints, followup: postFollowup },
		useSessionAttachments: empty,
		useMachineResources: empty,
		useScheduledMessages: empty,
		useScheduledActions: () => ({}),
		useSessions: empty,
		useMe: empty,
		useVoiceConfig: empty
	};
});

const text = (content: string, over: Record<string, unknown> = {}) =>
	({ type: 'text', content, meta: false, ts: 1, seq: 1, ...over }) as AgentEvent;
const turnEnd = { type: 'turn_end', ts: 2, seq: 2 } as AgentEvent;
const QUESTION = text('The draft is ready.\n\nShould I post it?');

function makeWorld(over: Partial<SessionListItem> = {}) {
	return {
		session: {
			id: 'dddddddd-0000-0000-0000-000000000004',
			machine_id: 'm1',
			machine_name: 'workbench',
			adapter_id: 'claude-code',
			status: 'active',
			bucket: 'done',
			last_activity_at: new Date().toISOString(),
			...over
		} as SessionListItem,
		events: [QUESTION, turnEnd] as AgentEvent[],
		busy: false,
		stream: {
			working: false,
			answering: false,
			ask: null,
			plan: null,
			perms: [],
			pendingReplies: new Set()
		} as QuickReplyInputs['stream']
	};
}
type World = ReturnType<typeof makeWorld>;

let comp: ReturnType<typeof mount> | null = null;
const onsend = vi.fn();

beforeEach(async () => {
	localStorage.clear();
	await attachmentStore.clearAll();
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	vi.clearAllMocks();
});

const settle = async () => {
	await new Promise((r) => setTimeout(r, 0));
	flushSync();
};

async function render(over: Partial<SessionListItem> = {}, extra: Record<string, unknown> = {}): Promise<World> {
	const world = $state(makeWorld(over));
	comp = mount(Host, {
		target: document.body,
		props: {
			inputs: {
				session: () => world.session,
				events: () => world.events,
				stream: world.stream,
				busy: () => world.busy
			},
			composerProps: {
				session: world.session,
				archived: false,
				lastAgentAt: null,
				supportsAttachments: true,
				scroll: { textarea: null } as unknown as ScrollController,
				onsend,
				stageFiles: async () => ({ paths: [] }),
				onNewFromScript: vi.fn(),
				...extra
			}
		}
	});
	flushSync();
	await settle();
	return world;
}

const row = () => document.querySelector('[role="group"][aria-label="Quick replies"]');
const button = (label: string) => {
	const b = [...(row()?.querySelectorAll('button') ?? [])].find((el) => el.textContent?.trim() === label);
	if (!b) throw new Error(`no "${label}" quick reply`);
	return b;
};
const box = () => document.querySelector('textarea') as HTMLTextAreaElement;
const type = (value: string) => {
	box().value = value;
	box().dispatchEvent(new Event('input', { bubbles: true }));
	flushSync();
};

describe('quick replies under a confirmation question', () => {
	it('clicking Yes sends exactly "Yes" once through the composer and the row goes away', async () => {
		await render();
		expect([...(row()?.querySelectorAll('button') ?? [])].map((b) => b.textContent?.trim())).toEqual(['Yes', 'No']);
		button('Yes').click();
		flushSync();
		expect(row()).toBeNull();
		await settle();
		expect(onsend.mock.calls).toEqual([['Yes', false, 'auto', false]]);
		expect(box().value).toBe('');
		expect(row()).toBeNull();
	});

	it('clicking No sends "No"', async () => {
		await render();
		button('No').click();
		await settle();
		expect(onsend.mock.calls).toEqual([['No', false, 'auto', false]]);
	});

	it('a double click sends once', async () => {
		await render();
		const yes = button('Yes');
		yes.click();
		yes.click();
		await settle();
		yes.click();
		await settle();
		expect(onsend).toHaveBeenCalledTimes(1);
	});

	it('on a cold cache starts the follow-up a typed message would start', async () => {
		postFollowup.mockResolvedValue({ state: 'pending' });
		await render(
			{ last_activity_at: new Date(Date.now() - 24 * 3_600_000).toISOString() },
			{ onFollowup: vi.fn(), onfollowupstarted: vi.fn() }
		);
		button('Yes').click();
		await vi.waitFor(() => expect(postFollowup).toHaveBeenCalledTimes(1));
		await settle();
		expect(postFollowup.mock.calls[0][1]).toMatchObject({ instruction: 'Yes', reason: 'cold' });
		expect(onsend).not.toHaveBeenCalled();
		expect(row()).toBeNull();
	});

	it('hides while the composer holds text', async () => {
		await render();
		expect(row()).not.toBeNull();
		type('wait');
		expect(row()).toBeNull();
	});

	it('hides while a file is attached', async () => {
		await render();
		expect(row()).not.toBeNull();
		const picker = document.querySelector('input[type="file"]') as HTMLInputElement;
		Object.defineProperty(picker, 'files', { value: [new File(['log'], 'notes.txt', { type: 'text/plain' })] });
		picker.dispatchEvent(new Event('change', { bubbles: true }));
		flushSync();
		await settle();
		expect(row()).toBeNull();
	});

	const blockers: [string, (w: World) => void][] = [
		['a question form is live', (w) => (w.stream.ask = { question: 'Which?' } as World['stream']['ask'])],
		['a plan prompt is live', (w) => (w.stream.plan = { plan: '# plan' } as World['stream']['plan'])],
		['a permission prompt is live', (w) => (w.stream.perms = [{ request_id: 'r1' }] as World['stream']['perms'])],
		['an answer is in flight', (w) => (w.stream.answering = true)],
		['a turn is running', (w) => (w.stream.working = true)],
		['the session list says it is working', (w) => (w.session.bucket = 'working')],
		['a send is pending', (w) => (w.stream.pendingReplies = new Set([1]))],
		['a prompt is queued', (w) => (w.busy = true)],
		['the session is archived', (w) => (w.session.status = 'archived')],
		['the session ended', (w) => (w.session.ended_at = '2026-12-01T00:00:00Z')],
		['a user message follows', (w) => (w.events = [...w.events, { type: 'reply', content: 'hi', ts: 3, seq: 3 }])]
	];
	it.each(blockers)('hides when %s', async (_name, block) => {
		const world = await render();
		expect(row()).not.toBeNull();
		block(world);
		flushSync();
		expect(row()).toBeNull();
	});
});

describe('closingProse', () => {
	it('sees through the bookkeeping that trails a turn', () => {
		const trail = [
			text('turn_duration:1200', { kind: 'turn_annotation' }),
			turnEnd,
			{ type: 'turn_summary', detail: 'done', needs_action: false, ts: 3 },
			{ type: 'heartbeat', tokens_in: 0, tokens_out: 0, cost_usd: 0, ts: 4 }
		] as AgentEvent[];
		expect(closingProse([QUESTION, ...trail])).toBe(QUESTION);
	});

	it.each([
		['a user turn from history', text('▷ User: Should I post it?')],
		['thinking', text('Should I post it?', { kind: 'thinking' })],
		['a marker', text('Model changed', { kind: 'system_marker' })],
		['a queued prompt', text('later', { kind: 'queue_op', operation: 'queued' })],
		['a tool call', { type: 'tool_call', tool: 'Bash', input: {}, ts: 3 } as AgentEvent],
		['a context reset', { type: 'context_reset', ts: 3 } as AgentEvent]
	])('is null after %s', (_name, last) => {
		expect(closingProse([QUESTION, last])).toBeNull();
	});
});
