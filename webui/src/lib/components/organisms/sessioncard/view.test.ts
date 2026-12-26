import { describe, expect, it } from 'vitest';
import type { SessionListItem } from '@bindings/SessionListItem';
import { buildView, needsYouOf, projectOf, queuedMachineOf, railOf, rowBarOf, scheduledLaunchOf, statusLabel, titleOf } from './view';

const session = (over: Partial<SessionListItem>): SessionListItem =>
	({ id: 'a1e5bd0f2c3d4e5f6', labels: [], working_dir: '/home/me/cctui', ...over }) as SessionListItem;

describe('titleOf', () => {
	it('names a Task subagent from its sidecar description', () => {
		// The daemon persists the sidecar `description` as the session name, so
		// the row reads as the task instead of a 6-char hash.
		expect(titleOf(session({ name: 'Global competitors research' }), true)).toBe(
			'Global competitors research'
		);
	});

	it('still falls back to the 6-char id for a nameless child', () => {
		expect(titleOf(session({ name: null }), true)).toBe('a1e5bd');
		expect(titleOf(session({ name: '' }), true)).toBe('a1e5bd');
	});

	it('shows the agent title beside a pinned name', () => {
		const metadata = { name_source: 'user', agent_title: 'super orchestrator resume' };
		expect(titleOf(session({ name: 'SUPER ORCHESTRATOR', metadata }), false)).toBe(
			'SUPER ORCHESTRATOR (super orchestrator resume)'
		);
	});

	it('names a top-level session from its working dir', () => {
		expect(titleOf(session({ name: null }), false)).toBe('cctui');
		expect(titleOf(session({ name: null, working_dir: '' }), false)).toBe('a1e5bd0f2c3d4e5f6');
	});
});

describe('scheduledLaunchOf', () => {
	it('is null for a draft with no queued launch', () => {
		expect(scheduledLaunchOf(session({ launch_at: null }))).toBeNull();
		expect(scheduledLaunchOf(session({}))).toBeNull();
	});

	it('reads the queued launch time and its last failure', () => {
		const at = '2026-10-02T07:30:00Z';
		const got = scheduledLaunchOf(session({ launch_at: at, launch_error: 'machine offline' }));
		expect(got?.at.toISOString()).toBe(new Date(at).toISOString());
		expect(got?.error).toBe('machine offline');
	});

	it('ignores an unparseable launch time rather than rendering Invalid Date', () => {
		expect(scheduledLaunchOf(session({ launch_at: 'never' }))).toBeNull();
	});
});

describe('needsYouOf', () => {
	it('is null when the server sent no counts, or only zeroes', () => {
		expect(needsYouOf(session({}))).toBeNull();
		expect(
			needsYouOf(session({ user_actions: { open: 0, blocking: 0, child_open: 0, child_blocking: 0 } }))
		).toBeNull();
	});

	it('reports the open items on the session itself and whether any blocks', () => {
		const got = needsYouOf(
			session({ user_actions: { open: 3, blocking: 1, child_open: 0, child_blocking: 0 } })
		);
		expect(got).toEqual({ count: 3, child: 0, blocking: true });
	});

	it('surfaces a child that is blocked on the user even when the parent is not', () => {
		const got = needsYouOf(
			session({ user_actions: { open: 0, blocking: 0, child_open: 2, child_blocking: 1 } })
		);
		expect(got).toEqual({ count: 0, child: 2, blocking: true });
	});

	it('does not treat a non-blocking child item as blocking', () => {
		const got = needsYouOf(
			session({ user_actions: { open: 1, blocking: 0, child_open: 1, child_blocking: 0 } })
		);
		expect(got?.blocking).toBe(false);
	});
});

describe('railOf', () => {
	it('marks needs-input above working, and nothing for idle, stale or archived rows', () => {
		expect(railOf(session({ bucket: 'working' }), true, false)).toBe('attention');
		expect(railOf(session({ bucket: 'working', status: 'active' }), false, false)).toBe('working');
		expect(railOf(session({ bucket: 'working' }), false, true)).toBeNull();
		expect(railOf(session({ bucket: 'working', status: 'archived' }), false, false)).toBeNull();
		expect(railOf(session({ bucket: 'done' }), false, false)).toBeNull();
	});

	it('marks a failed end red, never a colour-by hue', () => {
		const failed = { kind: 'crashed', label: 'crashed', badge: 'crashed', detail: null, tone: 'danger', muted: false };
		expect(railOf(session({ bucket: 'done' }), false, false, failed as never)).toBe('failed');
		expect(railOf(session({ bucket: 'done' }), false, false, { ...failed, muted: true } as never)).toBeNull();
		expect(railOf(session({ bucket: 'done', machine_kind: 'dispatch' }), false, false)).toBeNull();
	});
});

describe('projectOf', () => {
	it('is empty for the root', () => {
		expect(projectOf('/')).toBe('');
	});
});

describe('queuedMachineOf', () => {
	it('names the machine a queued spawn waits for', () => {
		expect(queuedMachineOf(session({ status: 'queued', machine_id: 'm-1', machine_name: 'laptop' }))).toBe('laptop');
		expect(queuedMachineOf(session({ status: 'queued', machine_id: 'm-1', machine_name: null }))).toBe('m-1');
	});

	it('is null for any other session', () => {
		expect(queuedMachineOf(session({ status: 'active', machine_id: 'm-1', machine_name: 'laptop' }))).toBeNull();
	});

	it('labels the queued state', () => {
		expect(statusLabel('queued')).toBe('queued');
	});
});

describe('rowBarOf', () => {
	it('paints the color-by hue unless a subagent or status bar takes the edge', () => {
		expect(rowBarOf(null, false, 200)).toBe('hsl(200 var(--mach-border-sl))');
		expect(rowBarOf('attention', false, 200)).toBe('var(--attention-bar)');
		expect(rowBarOf('failed', false, null)).toBe('var(--danger)');
		expect(rowBarOf(null, true, 200)).toContain('var(--info)');
		expect(rowBarOf('working', false, null)).toBe('transparent');
	});
});

describe('a first message nobody took', () => {
	const at = '2026-12-26T11:13:53Z';
	const view = (over: Partial<SessionListItem>, afterMs: number) =>
		buildView(session({ status: 'active', registered_at: at, metadata: { first_prompt: true }, ...over }), {
			child: false,
			showMachine: false,
			now: Date.parse(at) + afterMs,
			preview: null,
			highlight: [],
			subagentCost: null,
			pendingCount: 0,
			unreadCount: 0,
			draft: false,
			draftLaunching: false
		});

	it('is said after a minute, with the bar of a session that waits', () => {
		expect(view({}, 59_000).unheard).toBe(false);
		expect(view({}, 60_000)).toMatchObject({ unheard: true, rail: 'attention' });
	});

	it('is not said of a session that answered, had no message, asks or is over', () => {
		for (const over of [
			{ last_message_at: at },
			{ last_tool_at: at },
			{ metadata: {} },
			{ attention: 'needs_input' },
			{ status: 'archived' },
			{ ended_at: at }
		] as Partial<SessionListItem>[])
			expect(view(over, 600_000).unheard, JSON.stringify(over)).toBe(false);
	});
});
