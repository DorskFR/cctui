// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { SessionOutcome } from '@bindings/SessionOutcome';
vi.mock('./SessionEventsPanel.svelte', async () => await import('./SessionEventsPanel.stub.svelte'));
import ActivityBanner from './ActivityBanner.svelte';
import type { ConversationStream } from './stream.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const stream = (over: Partial<ConversationStream> = {}) =>
	({
		working: false,
		ask: null,
		plan: null,
		perms: [],
		todos: null,
		todoProgress: null,
		currentTool: null,
		turnStartedAt: null,
		turnTokensIn: 0,
		turnTokensOut: 0,
		lastAssistantLine: null,
		...over
	}) as unknown as ConversationStream;

const render = (
	s: ConversationStream,
	archived = false,
	extra: {
		needsInput?: boolean;
		waitingSince?: number | null;
		outcome?: SessionOutcome | null;
		lines?: { role: string; text?: string; ts: number }[];
		sessionId?: string;
	} = {}
) => {
	comp = mount(ActivityBanner, { target: document.body, props: { stream: s, archived, ...extra } });
	return document.body;
};

const text = () => document.body.textContent ?? '';

describe('ActivityBanner', () => {
	it('collapses to a thin idle state rather than a stale last activity', () => {
		render(stream({ lastAssistantLine: 'Committing the bootstrap.' }));
		const el = document.querySelector('.activity');
		expect(el).not.toBeNull();
		expect(el?.classList.contains('idle')).toBe(true);
		// The stale line must not leak into the idle banner.
		expect(text()).not.toContain('Committing the bootstrap.');
		expect(document.querySelector('.sub')).toBeNull();
	});

	it('opens the events of the session from the resting line, and closes them again', () => {
		render(stream(), false, { sessionId: 's1' });
		const b = document.querySelector<HTMLButtonElement>('[data-testid="events-toggle"]');
		expect(b?.getAttribute('aria-expanded')).toBe('false');
		expect(document.querySelector('[data-testid="events-stub"]')).toBeNull();
		b?.click();
		flushSync();
		expect(document.querySelector('[data-testid="events-stub"]')?.textContent).toBe('s1');
		b?.click();
		flushSync();
		expect(document.querySelector('[data-testid="events-stub"]')).toBeNull();
	});

	it('is no button while the agent works', () => {
		render(stream({ working: true }), false, { sessionId: 's1' });
		expect(document.querySelector('[data-testid="events-toggle"]')).toBeNull();
	});

	it('renders nothing at all for an archived session', () => {
		render(stream({ working: true }), true);
		expect(document.querySelector('.activity')).toBeNull();
	});

	it('stays idle while the agent is blocked on the user', () => {
		const blocked = [
			{ ask: { question: 'which?', questions: null } },
			{ plan: { plan: '# plan' } },
			{
				perms: [
					{
						session_id: 's1',
						request_id: 'r1',
						tool_name: 'Bash',
						description: 'run a command',
						input_preview: 'ls'
					}
				]
			}
		];
		for (const b of blocked) {
			render(stream({ working: true, lastAssistantLine: 'thinking', ...b }));
			expect(document.querySelector('.activity')?.classList.contains('idle')).toBe(true);
			unmount(comp!);
			comp = null;
			document.body.innerHTML = '';
		}
	});

	it('prefers the in_progress task activeForm as the status line', () => {
		render(
			stream({
				working: true,
				turnStartedAt: Date.now(),
				lastAssistantLine: 'some older prose',
				todoProgress: {
					items: [{ content: 'b', status: 'in_progress', activeForm: 'Wiring the parser' }],
					done: 2,
					total: 5,
					inProgress: { content: 'b', status: 'in_progress', activeForm: 'Wiring the parser' }
				}
			})
		);
		expect(text()).toContain('Wiring the parser');
		expect(text()).toContain('2/5');
	});

	it('falls back to the last assistant line when no tool is running', () => {
		render(stream({ working: true, turnStartedAt: Date.now(), lastAssistantLine: 'Test passes.' }));
		expect(text()).toContain('Test passes.');
	});

	it('renders a long tool invocation truncated on one line, with the full text only as a tooltip', () => {
		const summary = `$ ${'x'.repeat(200)}`.slice(0, 139) + '…';
		render(
			stream({
				working: true,
				turnStartedAt: Date.now(),
				currentTool: { tool: 'Bash', summary, startedAt: Date.now() }
			})
		);
		const sub = document.querySelector('.sub .status') as HTMLElement;
		expect(sub).not.toBeNull();
		expect(sub.textContent?.trim().length).toBeLessThanOrEqual(140);
		expect(sub.getAttribute('title')).toBe(summary);
		// The banner never exceeds its two rows, however long the invocation.
		expect(document.querySelectorAll('.activity .row')).toHaveLength(2);
	});

	it('shows only one row when a tool has no usable summary', () => {
		render(
			stream({
				working: true,
				turnStartedAt: Date.now(),
				currentTool: { tool: 'Bash', summary: '', startedAt: Date.now() }
			})
		);
		expect(document.querySelectorAll('.activity .row')).toHaveLength(1);
		expect(text()).toContain('Bash');
	});

	it('shows per-turn token counters only once tokens have accrued', () => {
		render(stream({ working: true, turnStartedAt: Date.now(), lastAssistantLine: 'x' }));
		expect(text()).not.toContain('↓');
		unmount(comp!);
		comp = null;
		document.body.innerHTML = '';

		render(
			stream({ working: true, turnStartedAt: Date.now(), turnTokensIn: 120, turnTokensOut: 34, lastAssistantLine: 'x' })
		);
		expect(text()).toContain('↓120');
		expect(text()).toContain('↑34');
	});

	it('shows the waiting state with its age instead of Idle when the session needs input', () => {
		render(stream(), false, { needsInput: true, waitingSince: Date.now() - 19 * 60_000 });
		const el = document.querySelector('.activity');
		expect(el?.classList.contains('waiting')).toBe(true);
		expect(el?.classList.contains('idle')).toBe(false);
		expect(el?.getAttribute('data-journey-key')).toBe('waiting');
		expect(text()).toContain('Waiting for you · 19m');
		expect(text()).not.toContain('Idle');
	});

	it('beside what waits for the user the line says since when it is idle, and only the words open it', () => {
		const outcome = {
			id: 'o', session_id: 's', dispatch_id: null, turn_seq: null, status: 'needs_input', headline: 'Which one?',
			body: null, evidence: [], source: 'tool', created_at: new Date().toISOString()
		} as unknown as SessionOutcome;
		render(stream(), false, { needsInput: true, waitingSince: Date.now() - 3 * 60_000, outcome });
		expect(document.querySelector('.activity .status')?.textContent?.trim()).toBe('Idle · 3m');
		const buttons = [...document.querySelectorAll('.activity button')];
		expect(buttons.map((b) => b.textContent?.trim())).toEqual(['Waiting for you']);
		expect(buttons[0].contains(document.querySelector('.activity .status'))).toBe(false);
	});

	it('shows the waiting state without an age when the wait start is unknown', () => {
		render(stream(), false, { needsInput: true, waitingSince: null });
		expect(text().trim()).toBe('Waiting for you');
	});

	it('keeps the live turn status over the waiting state while a turn runs', () => {
		render(stream({ working: true, turnStartedAt: Date.now(), lastAssistantLine: 'Test passes.' }), false, {
			needsInput: true,
			waitingSince: Date.now()
		});
		expect(document.querySelector('.activity')?.classList.contains('waiting')).toBe(false);
		expect(text()).toContain('Test passes.');
	});
});

const AT = Date.parse('2026-11-16T10:00:00Z');
const outcome = (over: Partial<SessionOutcome> = {}): SessionOutcome => ({
	id: 'o-1',
	session_id: 's-1',
	status: 'result',
	headline: 'The passkey code follows the reference service',
	body: 'The **email templates** are still placeholders.',
	evidence: ['https://example.test/pull/123', 'src/auth/passkey/templates/'],
	source: 'tool',
	created_at: new Date(AT).toISOString(),
	...over
});
const before = [
	{ role: 'user', text: 'check the passkey code', ts: AT - 60_000 },
	{ role: 'assistant', text: 'Looked at it.', ts: AT - 1_000 }
];
const row = () => document.querySelector('[data-testid="outcome-status"]');
const panel = () => document.querySelector('[data-testid="outcome-details"]');
const details = () => row()?.querySelector('button') as HTMLButtonElement;
const reset = () => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
};
const noGreen = () => {
	expect(document.querySelector('.tone-success, .btn-tone-success')).toBeNull();
	expect(document.body.innerHTML).not.toMatch(/var\(--(ok|success)\)/);
};

describe('ActivityBanner outcome', () => {
	it('shows Idle when the session has no outcome', () => {
		render(stream(), false, { outcome: null, lines: before });
		expect(row()).toBeNull();
		expect(text()).toContain('Idle');
	});

	it('replaces Idle with each status, its label and tone, never green', () => {
		const cases = [
			{ status: 'result', label: 'Done', tone: 'neutral' },
			{ status: 'needs_input', label: 'Needs you', tone: 'warn' },
			{ status: 'failed', label: 'Failed', tone: 'danger' }
		] as const;
		for (const c of cases) {
			render(stream(), false, { outcome: outcome({ status: c.status }), lines: before });
			expect(row()?.getAttribute('data-tone')).toBe(c.tone);
			expect(row()?.textContent).toContain(c.label);
			expect(row()?.textContent).toContain('·');
			expect(row()?.textContent).toContain('The passkey code follows the reference service');
			expect(text()).not.toContain('Idle');
			expect(document.querySelector('.activity')?.getAttribute('data-journey-key')).toBe('outcome');
			expect(details().textContent?.trim()).toBe('Details');
			expect(panel()).toBeNull();
			noGreen();
			reset();
		}
	});

	it('toggles the details panel above the bar with Details and Hide', () => {
		render(stream(), false, { outcome: outcome(), lines: before });
		details().click();
		flushSync();
		const p = panel() as HTMLElement;
		const bar = document.querySelector('.activity') as HTMLElement;
		expect(p).not.toBeNull();
		expect(details().getAttribute('aria-expanded')).toBe('true');
		expect(details().textContent?.trim()).toBe('Hide');
		expect(p.compareDocumentPosition(bar) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
		expect(p.querySelector('strong')?.textContent).toBe('email templates');
		const link = p.querySelector('a') as HTMLAnchorElement;
		expect(link.getAttribute('href')).toBe('https://example.test/pull/123');
		expect(link.getAttribute('target')).toBe('_blank');
		expect(p.textContent).toContain('src/auth/passkey/templates/');
		noGreen();
		details().click();
		flushSync();
		expect(panel()).toBeNull();
		expect(details().textContent?.trim()).toBe('Details');
	});

	it('leaves out a body the final reply already carries', () => {
		const lines = [...before, { role: 'assistant', text: 'Done. The email templates are still placeholders.', ts: AT - 500 }];
		render(stream(), false, { outcome: outcome(), lines });
		details().click();
		flushSync();
		expect(panel()?.querySelector('[data-testid="outcome-body"]')).toBeNull();
		expect(panel()?.textContent).toContain('The passkey code follows the reference service');
	});

	it('shows the live activity while a turn runs', () => {
		render(stream({ working: true, turnStartedAt: Date.now(), lastAssistantLine: 'Test passes.' }), false, {
			outcome: outcome(),
			lines: before
		});
		expect(row()).toBeNull();
		expect(text()).toContain('Test passes.');
	});

	it('shows the waiting state over the outcome', () => {
		render(stream(), false, { outcome: outcome({ status: 'needs_input' }), lines: before, needsInput: true });
		expect(row()).toBeNull();
		expect(text()).toContain('Waiting for you');
	});

	it('hides an outcome a newer user message follows, and an inferred one', () => {
		render(stream(), false, {
			outcome: outcome(),
			lines: [...before, { role: 'user', text: 'and the templates?', ts: AT + 5_000 }]
		});
		expect(row()).toBeNull();
		expect(text()).toContain('Idle');
		reset();
		render(stream(), false, { outcome: outcome({ source: 'inferred' }), lines: before });
		expect(row()).toBeNull();
	});
});
