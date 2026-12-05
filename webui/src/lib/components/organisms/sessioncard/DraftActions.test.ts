// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/queries/index.ts', async (importOriginal) => ({
	...(await importOriginal<typeof import('#lib/queries/index.ts')>()),
	useAccounts: () => ({ data: undefined })
}));
import type { SessionListItem } from '@bindings/SessionListItem';
import { flushSync, mount, unmount } from 'svelte';
import SessionCard from '../SessionCard.svelte';

let comp: ReturnType<typeof mount> | null = null;

afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

function draft(extra: Partial<SessionListItem> = {}): SessionListItem {
	return {
		id: 'draft-1',
		parent_id: null,
		machine_id: 'm1',
		machine_name: 'dev1',
		working_dir: '/home/dorsk/Documents/cctui',
		status: 'draft',
		liveness: 'offline',
		bucket: 'done',
		token_usage: { tokens_in: 0, tokens_out: 0, cache_read_tokens: 0, cache_creation_tokens: 0, cost_usd: 0 },
		metadata: { draft: { prompt: 'stage the rollout' } },
		adapter_id: 'claude-code',
		model: 'claude-opus-5-5',
		effort: 'high',
		auto_approve: false,
		cache_cold: false,
		hibernated: false,
		pinned: false,
		labels: [],
		unread_count: 0,
		tool_use_count: 0,
		has_token_credentials: false,
		account_traffic_observed: false,
		pr_links: [],
		last_message_text: null,
		last_message_at: new Date().toISOString(),
		...extra
	} as SessionListItem;
}

function render(props: Record<string, unknown> = {}) {
	const handlers = {
		onLaunch: vi.fn(),
		onEdit: vi.fn(),
		onDiscard: vi.fn(),
		onCancelSchedule: vi.fn(),
		onopen: vi.fn()
	};
	const host = document.createElement('div');
	document.body.appendChild(host);
	comp = mount(SessionCard, {
		target: host,
		props: { session: draft(), variant: 'row', draft: true, ...handlers, ...props }
	});
	flushSync();
	return { host, ...handlers };
}

const group = (host: HTMLElement) => host.querySelector<HTMLElement>('[data-tsu="ButtonGroup"]');
const button = (host: HTMLElement, name: string) =>
	[...(group(host)?.querySelectorAll<HTMLButtonElement>('button') ?? [])].find(
		(b) => b.textContent?.trim() === name
	);

describe('draft row actions', () => {
	it('render as one kit button group of kit buttons', () => {
		const { host } = render();
		const g = group(host);
		expect(g?.getAttribute('role')).toBe('group');
		expect(g?.getAttribute('aria-label')).toBe('Draft actions');
		const kids = [...(g?.children ?? [])];
		expect(kids.map((b) => b.textContent?.trim())).toEqual(['Launch', 'Edit', 'Discard']);
		expect(kids.every((b) => b.tagName === 'BUTTON' && b.getAttribute('data-tsu') === 'Button')).toBe(true);
		expect(kids[0].classList.contains('btn-primary')).toBe(true);
		expect(kids[2].classList.contains('btn-danger')).toBe(true);
		for (const b of kids) expect(b.classList.contains('btn-collapse-container')).toBe(true);
	});

	it('sit after the model and the time, last in the row', () => {
		const { host } = render();
		const row = host.querySelector<HTMLElement>('.sr')!;
		expect(row.lastElementChild?.contains(group(host))).toBe(true);
		const order = [...row.querySelectorAll('.model, .time, [data-tsu="ButtonGroup"]')];
		expect(order.at(-1)).toBe(group(host));
	});

	it('live outside the row text box, beside it rather than over it', () => {
		const { host } = render();
		const row = host.querySelector<HTMLElement>('.sr')!;
		const body = row.querySelector<HTMLElement>('.body')!;
		expect(body.parentElement).toBe(row);
		expect(body.contains(group(host))).toBe(false);
		expect(body.querySelector('.title')).not.toBeNull();
		expect(body.nextElementSibling?.contains(group(host))).toBe(true);
	});

	it('each button runs its own action and never the row', () => {
		const { host, onLaunch, onEdit, onDiscard, onopen } = render();
		button(host, 'Launch')!.click();
		expect(onLaunch).toHaveBeenCalledTimes(1);
		button(host, 'Discard')!.click();
		expect(onDiscard).toHaveBeenCalledTimes(1);
		expect(onEdit).not.toHaveBeenCalled();
		button(host, 'Edit')!.click();
		expect(onEdit).toHaveBeenCalledTimes(1);
		expect(onopen).not.toHaveBeenCalled();
	});

	it('a click on the row body opens the draft like Edit', () => {
		const { host, onEdit, onLaunch, onDiscard, onopen } = render();
		host.querySelector<HTMLElement>('.title')!.click();
		host.querySelector<HTMLElement>('.cwd')!.click();
		expect(onEdit).toHaveBeenCalledTimes(2);
		expect(onEdit.mock.calls[0][0].id).toBe('draft-1');
		expect(onLaunch).not.toHaveBeenCalled();
		expect(onDiscard).not.toHaveBeenCalled();
		expect(onopen).not.toHaveBeenCalled();
	});

	it('a scheduled draft offers Launch now and Cancel schedule, with the chip outside the group', () => {
		const at = new Date(Date.now() + 3_600_000).toISOString();
		const { host, onLaunch, onCancelSchedule, onEdit } = render({ session: draft({ launch_at: at }) });
		const g = group(host)!;
		expect([...g.children].map((b) => b.textContent?.trim())).toEqual([
			'Launch now',
			'Cancel schedule',
			'Edit',
			'Discard'
		]);
		const chip = host.querySelector('[data-journey="draft-scheduled"]');
		expect(chip).not.toBeNull();
		expect(g.contains(chip)).toBe(false);
		button(host, 'Cancel schedule')!.click();
		expect(onCancelSchedule).toHaveBeenCalledTimes(1);
		button(host, 'Launch now')!.click();
		expect(onLaunch).toHaveBeenCalledTimes(1);
		expect(onEdit).not.toHaveBeenCalled();
	});

	it('Launch shows busy while the draft launches', () => {
		const { host } = render({ draftLaunching: true });
		expect(button(host, 'Launch')!.getAttribute('aria-busy')).toBe('true');
	});
});
