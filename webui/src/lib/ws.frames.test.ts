// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { QueryClient } from '@tanstack/svelte-query';
import type { ServerEvent } from '@bindings/ServerEvent';
import { WsClient, type GithubEvent, type SessionEndedEvent } from './ws.svelte';
import { auth } from './auth.svelte';
import { qk } from './queries/keys';
import { toasts } from './toast.svelte';

// Fixtures mirror serde_json output: `Option::None` fields are omitted, not null.
const SID = 's1';
const ACCOUNT = '7d1c0a52-3f0e-4c47-9d8c-2b1e5f6a9c01';
const MACHINE = '0b6f2c1e-8a4d-4e2b-9f3a-5c7d1e2f3a4b';
const USER = '3f9a1b2c-4d5e-6f70-8192-a3b4c5d6e7f8';
const ROOM = '5c2e7a13-9b04-4f6d-8e21-7a0b3c4d5e6f';

const fixtures = {
	stream: {
		type: 'stream',
		session_id: SID,
		data: { type: 'text', content: '▷ User: hello  there', meta: false, ts: 1_700_000_000_000 }
	},
	status: { type: 'status', session_id: SID, status: 'active' },
	session_registered: {
		type: 'session_registered',
		session: {
			id: SID,
			parent_id: null,
			account_id: null,
			machine_id: MACHINE,
			working_dir: '/w',
			status: 'new',
			registered_at: '2026-01-01T00:00:00Z',
			last_heartbeat: '2026-01-01T00:00:00Z',
			metadata: {},
			adapter_id: 'claude-code'
		}
	},
	session_deregistered: { type: 'session_deregistered', session_id: SID },
	session_superseded: {
		type: 'session_superseded',
		followup_id: 'f1',
		from: SID,
		to: 's2',
		reason: 'cold',
		instruction: 'Carry on.',
		archived: true,
		archive_error: null,
		at: '2026-11-20T10:00:00Z'
	},
	followup_failed: {
		type: 'followup_failed',
		followup_id: 'f1',
		from: SID,
		reason: 'manual',
		instruction: 'Carry on.',
		error: 'no daemon on m1'
	},
	permission_request: {
		type: 'permission_request',
		session_id: SID,
		request_id: 'r1',
		tool_name: 'Bash',
		description: 'run ls',
		input_preview: 'ls'
	},
	permission_resolved: { type: 'permission_resolved', session_id: SID, request_id: 'r1' },
	ask_question: {
		type: 'ask_question',
		session_id: SID,
		question: 'Which one?',
		questions: [{ question: 'Which one?', header: 'Pick', options: [{ label: 'A' }], multiSelect: false }],
		preamble: 'Context first.'
	},
	ask_resolved: { type: 'ask_resolved', session_id: SID },
	plan_request: { type: 'plan_request', session_id: SID, plan: '# Plan' },
	plan_resolved: { type: 'plan_resolved', session_id: SID },
	command_result: { type: 'command_result', command_id: 'c1', ok: false, error: 'boom' },
	session_ended: { type: 'session_ended', session_id: SID, reason: 'crashed', detail: 'segfault' },
	message_ack: { type: 'message_ack', session_id: SID, client_msg_id: 'm1', ok: true },
	archive_manifest: { type: 'archive_manifest', machine_id: MACHINE, count: 3 },
	machine_liveness: { type: 'machine_liveness', machine_id: MACHINE, liveness: 'online' },
	machine_resources: {
		type: 'machine_resources',
		machine_id: MACHINE,
		resources: {
			cpu_pct: 25,
			mem_pct: 50,
			mem_used_bytes: 1024,
			mem_total_bytes: 2048,
			disk_pct: 10,
			disk_used_bytes: 10,
			disk_total_bytes: 100,
			disk_path: '/home/u'
		}
	},
	account_usage: {
		type: 'account_usage',
		account_id: ACCOUNT,
		usage: { windows: [], fetched_at: '2026-01-01T00:00:00Z' }
	},
	dispatcher_liveness: { type: 'dispatcher_liveness', dispatcher_id: MACHINE, liveness: 'stale' },
	archive_uploaded: {
		type: 'archive_uploaded',
		machine_id: MACHINE,
		project_dir: '-w',
		session_id: SID,
		size_bytes: 42,
		sha256: 'ab'.repeat(32)
	},
	github_event: {
		type: 'github_event',
		kind: 'pull',
		payload: { connector_id: 'gh1', repo: 'o/r', pull_number: 7 }
	},
	soft_limit_reached: {
		type: 'soft_limit_reached',
		session_id: SID,
		account_id: ACCOUNT,
		account_name: 'work',
		reason: 'five_hour at 95%',
		retry_after_secs: 600
	},
	soft_limit_cleared: { type: 'soft_limit_cleared', session_id: SID },
	limit_reset_redeemed: {
		type: 'limit_reset_redeemed',
		account_id: ACCOUNT,
		account_name: 'work',
		provider: 'openai',
		outcome: 'reset',
		credit_id: 'credit-1'
	},
	tool_call_blocked: { type: 'tool_call_blocked', session_id: SID, tool_name: 'Bash', rule: 'rm -rf' },
	pty_chunk: { type: 'pty_chunk', session_id: SID, data: 'aGk=' },
	sign_in_link: { type: 'sign_in_link', session_id: SID, url: 'https://claude.com/cai/oauth/authorize?state=x' },
	guard_step_state: {
		type: 'guard_step_state',
		session_id: SID,
		state: {
			step: 2,
			title: 'Implement',
			allowed: 'all-read, Bash',
			disallowed: 'remote-write',
			transitions: [3],
			exit: true
		}
	},
	text_delta: { type: 'text_delta', session_id: SID, item_id: 'msg_01:0', delta: 'Hel' },
	scheduled_launch: {
		type: 'scheduled_launch',
		draft_id: SID,
		user_id: USER,
		state: 'scheduled',
		launch_at: '2026-10-02T07:30:00Z'
	},
	room_members: { type: 'room_members', room_id: ROOM, user_id: USER },
	user_actions: {
		type: 'user_actions',
		session_id: SID,
		actions: [
			{
				id: 'ua-1',
				title: 'Approve PR #12',
				kind: 'decision',
				blocking: true,
				status: 'open',
				created_at: '2026-09-30T10:00:00Z'
			}
		]
	},
	event: {
		type: 'event',
		event: {
			id: 7,
			occurred_at: '2026-10-02T07:30:00Z',
			kind: 'session.ended',
			severity: 'info',
			session_id: SID,
			machine_id: null,
			user_id: USER,
			actor: 'daemon',
			summary: 'wip ended (completed)',
			detail: { end_reason: 'completed', session_name: 'wip' }
		}
	},
	heartbeat: { type: 'heartbeat' },
	resync: { type: 'resync', session_id: SID },
	prompts_replayed: { type: 'prompts_replayed', session_id: SID },
	prompts_synced: { type: 'prompts_synced' },
	cctuiverse_changed: { type: 'cctuiverse_changed', user_id: USER, session_id: SID, room_id: null },
	voice_calls_changed: { type: 'voice_calls_changed', session_id: SID },
	hidden_owners_changed: { type: 'hidden_owners_changed', user_id: USER },
	lending_changed: { type: 'lending_changed', user_id: USER, app: 'demo', machine_id: 'm-1', session_id: SID },
	session_outcome: {
		type: 'session_outcome',
		session_id: SID,
		outcome: {
			id: 'o-1',
			session_id: SID,
			status: 'result',
			headline: 'Opened PR 12',
			source: 'tool',
			created_at: '2026-10-02T07:30:00Z'
		}
	},
	notification: {
		type: 'notification',
		notification: {
			id: '00000000-0000-0000-0000-0000000000a1',
			user_id: USER,
			kind: 'approval',
			severity: 'high',
			session_id: SID,
			machine_id: null,
			subject_kind: 'outcome',
			subject_id: 'o-1',
			collapse_key: `approval:${SID}`,
			title: 'Release 1.2?',
			body: null,
			tags: null,
			actions: [{ id: 'approve', label: 'Approve' }],
			state: 'delivered',
			repeat_count: 1,
			decision: null,
			decision_note: null,
			acted_channel: null,
			acted_by: null,
			resolved_reason: null,
			created_at: '2026-11-16T10:00:00Z',
			updated_at: '2026-11-16T10:00:00Z',
			read_at: null,
			acted_at: null,
			resolved_at: null,
			expires_at: '2026-11-23T10:00:00Z'
		}
	},
	notifications_unread: { type: 'notifications_unread', user_id: USER, count: 2 }
} satisfies { [K in ServerEvent['type']]: Extract<ServerEvent, { type: K }> };

class FakeSocket {
	static OPEN = 1;
	readyState = 0;
	sent: Record<string, unknown>[] = [];
	onopen: (() => void) | null = null;
	onmessage: ((ev: { data: string }) => void) | null = null;
	onclose: (() => void) | null = null;
	onerror: (() => void) | null = null;
	constructor() {
		sockets.push(this);
	}
	send(raw: string) {
		this.sent.push(JSON.parse(raw));
	}
	close() {
		this.readyState = 3;
		this.onclose?.();
	}
	deliver(obj: ServerEvent) {
		this.onmessage?.({ data: JSON.stringify(obj) });
	}
}

let sockets: FakeSocket[] = [];
let realWs: unknown;

beforeEach(() => {
	sockets = [];
	realWs = (globalThis as Record<string, unknown>).WebSocket;
	(globalThis as Record<string, unknown>).WebSocket = FakeSocket;
	auth.isAuthed = true;
	vi.useFakeTimers();
});

afterEach(() => {
	vi.useRealTimers();
	(globalThis as Record<string, unknown>).WebSocket = realWs;
});

function setup() {
	const qc = new QueryClient();
	const c = new WsClient();
	c.bindQueryClient(qc);
	c.connect();
	const sock = sockets.at(-1)!;
	sock.readyState = 1;
	sock.onopen?.();
	sock.deliver({ type: 'prompts_synced' });
	return { c, sock, qc };
}

describe('onFrame, one fixture per ServerEvent variant', () => {
	it('stream appends the event and patches the list with the user excerpt', () => {
		const { c, sock } = setup();
		const seen: unknown[] = [];
		const patches: unknown[] = [];
		c.onStream(SID, (ev) => seen.push(ev));
		c.onListPatch((p) => patches.push(p));
		sock.deliver(fixtures.stream);
		expect(seen).toEqual([fixtures.stream.data]);
		expect(patches).toEqual([
			{
				session_id: SID,
				last_message_text: 'hello there',
				last_message_at: new Date(fixtures.stream.data.ts).toISOString()
			}
		]);
	});

	it.each(['status', 'session_registered', 'session_deregistered', 'hidden_owners_changed'] as const)(
		'%s bumps the list refresh tick',
		(kind) => {
			const { c, sock } = setup();
			const before = c.changeTick;
			sock.deliver(fixtures[kind]);
			vi.advanceTimersByTime(2000);
			expect(c.changeTick).toBe(before + 1);
		}
	);

	it('a scheduled_launch patches the drafts list in place, with no refetch', () => {
		const { c, sock } = setup();
		const patches: unknown[] = [];
		c.onListPatch((p) => patches.push(p));
		const before = c.changeTick;
		sock.deliver(fixtures.scheduled_launch);
		sock.deliver({ ...fixtures.scheduled_launch, state: 'cancelled', launch_at: null });
		sock.deliver({
			...fixtures.scheduled_launch,
			state: 'failed',
			launch_at: null,
			last_error: 'machine offline'
		});
		sock.deliver({ ...fixtures.scheduled_launch, state: 'dead', launch_at: null, last_error: 'gone' });
		expect(patches).toEqual([
			{ session_id: SID, launch_at: '2026-10-02T07:30:00Z', launch_error: null },
			{ session_id: SID, launch_at: null, launch_error: null },
			{ session_id: SID, launch_error: 'machine offline' },
			{ session_id: SID, launch_error: 'gone' }
		]);
		vi.advanceTimersByTime(2000);
		expect(c.changeTick).toBe(before);
	});

	it('a launched draft is gone from the list, so it bumps the refresh tick', () => {
		const { c, sock } = setup();
		const patches: unknown[] = [];
		c.onListPatch((p) => patches.push(p));
		const before = c.changeTick;
		sock.deliver({ ...fixtures.scheduled_launch, state: 'launched', launch_at: null });
		expect(patches).toEqual([]);
		vi.advanceTimersByTime(2000);
		expect(c.changeTick).toBe(before + 1);
	});

	it('event hands the lifecycle row to onEvent listeners as-is', () => {
		const { c, sock } = setup();
		const seen: unknown[] = [];
		const off = c.onEvent((ev) => seen.push(ev));
		sock.deliver(fixtures.event);
		off();
		sock.deliver(fixtures.event);
		expect(seen).toEqual([fixtures.event.event]);
	});

	it.each(['session.archived', 'session.unarchived'])(
		'a %s lifecycle event (another tab, auto-archive, CctuiAgentArchive) bumps the list refresh tick',
		(kind) => {
			const { c, sock } = setup();
			const before = c.changeTick;
			sock.deliver({ ...fixtures.event, event: { ...fixtures.event.event, kind } });
			vi.advanceTimersByTime(2000);
			expect(c.changeTick).toBe(before + 1);
		}
	);

	it('other lifecycle events leave the list alone', () => {
		const { c, sock } = setup();
		const before = c.changeTick;
		sock.deliver(fixtures.event);
		vi.advanceTimersByTime(2000);
		expect(c.changeTick).toBe(before);
	});

	it('permission_request adds a prompt and permission_resolved removes it', () => {
		const { c, sock } = setup();
		let list: unknown[] = [];
		c.onPerms(SID, (l) => (list = l));
		sock.deliver(fixtures.permission_request);
		const { type: _, ...req } = fixtures.permission_request;
		expect(list).toEqual([req]);
		expect(c.pendingCount(SID)).toBe(1);
		sock.deliver(fixtures.permission_resolved);
		expect(list).toEqual([]);
	});

	it('ask_question sets the live ask and ask_resolved clears it', () => {
		const { c, sock } = setup();
		let ask: unknown = 'unset';
		c.onAsk(SID, (a) => (ask = a));
		sock.deliver(fixtures.ask_question);
		expect(ask).toEqual({
			question: 'Which one?',
			questions: fixtures.ask_question.questions,
			preamble: 'Context first.'
		});
		sock.deliver(fixtures.ask_resolved);
		expect(ask).toBeNull();
	});

	it('plan_request sets the live plan and plan_resolved clears it', () => {
		const { c, sock } = setup();
		let plan: unknown = 'unset';
		c.onPlan(SID, (p) => (plan = p));
		sock.deliver(fixtures.plan_request);
		expect(plan).toEqual({ plan: '# Plan', preamble: null });
		sock.deliver(fixtures.plan_resolved);
		expect(plan).toBeNull();
	});

	it('prompts_replayed with no replay pending leaves the held prompts alone', () => {
		const { c, sock } = setup();
		let plan: unknown = 'unset';
		c.onPlan(SID, (p) => (plan = p));
		sock.deliver(fixtures.plan_request);
		sock.deliver(fixtures.prompts_replayed);
		expect(plan).toEqual({ plan: '# Plan', preamble: null });
	});

	it('command_result resolves the awaiting command', async () => {
		const { c, sock } = setup();
		const out = c.awaitCommand('c1');
		sock.deliver(fixtures.command_result);
		await expect(out).resolves.toEqual({ ok: false, error: 'boom' });
	});

	it('session_ended notifies end listeners with the detail', () => {
		const { c, sock } = setup();
		const ends: SessionEndedEvent[] = [];
		c.onSessionEnded((ev) => ends.push(ev));
		sock.deliver(fixtures.session_ended);
		expect(ends).toEqual([{ session_id: SID, reason: 'crashed', detail: 'segfault' }]);
	});

	it('session_superseded reaches the listeners of the superseded session and refreshes the list', () => {
		const { c, sock } = setup();
		const seen: unknown[] = [];
		const other: unknown[] = [];
		c.onSuperseded(SID, (ev) => seen.push(ev));
		c.onSuperseded('s2', (ev) => other.push(ev));
		const before = c.changeTick;
		sock.deliver(fixtures.session_superseded);
		const { type: _, ...ev } = fixtures.session_superseded;
		expect(seen).toEqual([ev]);
		expect(other).toEqual([]);
		vi.advanceTimersByTime(2000);
		expect(c.changeTick).toBe(before + 1);
	});

	it('followup_failed reaches the listeners of the source session', () => {
		const { c, sock } = setup();
		const seen: unknown[] = [];
		const off = c.onFollowupFailed(SID, (ev) => seen.push(ev));
		sock.deliver(fixtures.followup_failed);
		off();
		sock.deliver(fixtures.followup_failed);
		const { type: _, ...ev } = fixtures.followup_failed;
		expect(seen).toEqual([ev]);
	});

	it('a send refused by a follow-up in progress toasts instead of failing silently', () => {
		const { c, sock } = setup();
		const info = vi.spyOn(toasts, 'info');
		c.trackedSend(SID, 'hi', 1);
		const frame = sock.sent.find((f) => f.type === 'message');
		sock.deliver({
			...fixtures.message_ack,
			client_msg_id: frame?.client_msg_id as string,
			ok: false,
			error: 'a follow-up of this session is in progress'
		});
		expect(info).toHaveBeenCalledTimes(1);
		info.mockRestore();
	});

	it('message_ack without a command id settles the tracked send', () => {
		const { c, sock } = setup();
		c.trackedSend(SID, 'hi', 1);
		const frame = sock.sent.find((f) => f.type === 'message');
		const clientMsgId = frame?.client_msg_id as string;
		expect(c.deliverySnapshot(SID).pending.has(1)).toBe(true);
		sock.deliver({ ...fixtures.message_ack, client_msg_id: clientMsgId });
		expect(c.deliverySnapshot(SID).pending.size).toBe(0);
	});

	it.each(['archive_manifest', 'machine_liveness', 'dispatcher_liveness', 'archive_uploaded', 'heartbeat'] as const)(
		'%s is accepted without side effects',
		(kind) => {
			const { c, sock } = setup();
			const before = c.changeTick;
			expect(() => sock.deliver(fixtures[kind])).not.toThrow();
			vi.advanceTimersByTime(2000);
			expect(c.changeTick).toBe(before);
		}
	);

	it('machine_resources reaches resource listeners', () => {
		const { c, sock } = setup();
		const seen: unknown[] = [];
		c.onMachineResources((ev) => seen.push(ev));
		sock.deliver(fixtures.machine_resources);
		expect(seen).toEqual([{ machine_id: MACHINE, resources: fixtures.machine_resources.resources }]);
	});

	it('account_usage reaches usage listeners', () => {
		const { c, sock } = setup();
		const seen: unknown[] = [];
		c.onAccountUsage((ev) => seen.push(ev));
		sock.deliver(fixtures.account_usage);
		expect(seen).toEqual([{ account_id: ACCOUNT, usage: fixtures.account_usage.usage }]);
	});

	it('github_event reaches inbox listeners', () => {
		const { c, sock } = setup();
		const seen: GithubEvent[] = [];
		c.onGithubEvent((ev) => seen.push(ev));
		sock.deliver(fixtures.github_event);
		expect(seen).toEqual([{ kind: 'pull', payload: fixtures.github_event.payload }]);
	});

	it('soft_limit_reached sets the block and soft_limit_cleared clears it', () => {
		const { c, sock } = setup();
		let sl: unknown = 'unset';
		c.onSoftLimit(SID, (v) => (sl = v));
		sock.deliver(fixtures.soft_limit_reached);
		expect(sl).toEqual({
			account_id: ACCOUNT,
			account_name: 'work',
			reason: 'five_hour at 95%',
			retry_after_secs: 600
		});
		sock.deliver(fixtures.soft_limit_cleared);
		expect(sl).toBeNull();
	});

	it('tool_call_blocked sets the tool block', () => {
		const { c, sock } = setup();
		let b: unknown = 'unset';
		c.onToolBlock(SID, (v) => (b = v));
		sock.deliver(fixtures.tool_call_blocked);
		expect(b).toEqual({ tool_name: 'Bash', rule: 'rm -rf' });
	});

	it('guard_step_state reaches the per-session listener and is kept for late readers', () => {
		const { c, sock } = setup();
		expect(c.guardStep(SID)).toBeNull();
		const seen: unknown[] = [];
		const off = c.onGuardStep(SID, (ev) => seen.push(ev));
		sock.deliver(fixtures.guard_step_state);
		expect(seen).toEqual([{ session_id: SID, state: fixtures.guard_step_state.state }]);
		expect(c.guardStep(SID)).toEqual(fixtures.guard_step_state.state);
		off();
		sock.deliver({ ...fixtures.guard_step_state, state: { ...fixtures.guard_step_state.state, step: 3 } });
		expect(seen).toHaveLength(1);
		expect(c.guardStep(SID)?.step).toBe(3);
	});

	it('a guard step refreshes the list only when what the session is stuck on changes', () => {
		const { c, sock } = setup();
		const send = (step: number, again?: { step: number; call: string; times: number }) => {
			const before = c.changeTick;
			const calls = { binds: true, steps: [], refused: [], again };
			sock.deliver({ ...fixtures.guard_step_state, state: { ...fixtures.guard_step_state.state, step, calls } });
			vi.advanceTimersByTime(2500);
			return c.changeTick > before;
		};
		vi.useFakeTimers();
		const again = { step: 1, call: 'git push', times: 3 };
		expect([send(1), send(1, again), send(1, again), send(2, again), send(3)]).toEqual([false, true, false, true, false]);
		vi.useRealTimers();
	});

	it('session_ended drops the guard step and tells its listeners', () => {
		const { c, sock } = setup();
		const seen: unknown[] = [];
		c.onGuardStep(SID, (ev) => seen.push(ev.state));
		sock.deliver(fixtures.guard_step_state);
		sock.deliver(fixtures.session_ended);
		expect(c.guardStep(SID)).toBeNull();
		expect(seen).toEqual([fixtures.guard_step_state.state, null]);
		sock.deliver(fixtures.session_ended);
		expect(seen).toHaveLength(2);
	});

	it('an HTTP guard seed never overwrites a frame that landed while it was in flight', async () => {
		const { c, sock } = setup();
		const step = (n: number) => ({ ...fixtures.guard_step_state.state, step: n });

		await c.seedGuardStep(SID, Promise.resolve(step(1)));
		expect(c.guardStep(SID)?.step).toBe(1);

		let answer!: (s: ReturnType<typeof step>) => void;
		const slow = c.seedGuardStep(SID, new Promise((r) => (answer = r)));
		sock.deliver({ ...fixtures.guard_step_state, state: step(3) });
		answer(step(2));
		await slow;
		expect(c.guardStep(SID)?.step).toBe(3);

		await c.seedGuardStep(SID, Promise.resolve(null));
		expect(c.guardStep(SID)?.step).toBe(3);
	});

	it('pty_chunk decodes base64 for terminal listeners', () => {
		const { c, sock } = setup();
		const chunks: Uint8Array[] = [];
		c.onPty(SID, (d) => chunks.push(d));
		sock.deliver(fixtures.pty_chunk);
		expect(Array.from(chunks[0])).toEqual([104, 105]);
	});

	it('sign_in_link reaches only its session listener', () => {
		const { c, sock } = setup();
		const urls: string[] = [];
		c.onSignInLink(SID, (u) => urls.push(u));
		sock.deliver({ ...fixtures.sign_in_link, session_id: 'other' });
		sock.deliver(fixtures.sign_in_link);
		expect(urls).toEqual([fixtures.sign_in_link.url]);
	});

	it('user_actions reaches the per-session listener and flags the session as needing input', () => {
		const { c, sock } = setup();
		const seen: unknown[] = [];
		const patches: unknown[] = [];
		c.onUserActions(SID, (list) => seen.push(list));
		c.onListPatch((p) => patches.push(p));
		sock.deliver(fixtures.user_actions);
		// The listener fires once with the empty seed, then with the pushed list.
		expect(seen.at(-1)).toEqual(fixtures.user_actions.actions);
		expect(patches).toEqual([
			{ session_id: SID, attention: 'needs_input', bucket: 'blocked' }
		]);
	});

	it('a list with no blocking item does not claim the session needs input', () => {
		const { c, sock } = setup();
		const patches: unknown[] = [];
		c.onListPatch((p) => patches.push(p));
		sock.deliver({
			...fixtures.user_actions,
			actions: [{ ...fixtures.user_actions.actions[0], blocking: false }]
		});
		expect(patches).toEqual([]);
	});

	it('resync invalidates the session conversation', () => {
		const { sock, qc } = setup();
		qc.setQueryData(qk.conversation(SID), []);
		sock.deliver(fixtures.resync);
		expect(qc.getQueryState(qk.conversation(SID))?.isInvalidated).toBe(true);
	});
});
