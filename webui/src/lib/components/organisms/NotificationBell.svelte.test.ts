// @vitest-environment happy-dom
import { flushSync, mount, tick, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Notification as Notice } from '@bindings/Notification';
import type { NotificationList } from '@bindings/NotificationList';
import { NotificationStore, type NotificationApi } from '#lib/notifications.svelte.ts';
import { ApiError } from '#lib/api.ts';
import type { WaitingItem } from '@bindings/WaitingItem';
import { WaitingStore, type WaitingApi } from '#lib/waiting.svelte.ts';
import { notify } from '#lib/notify.svelte.ts';
import { settings } from '#lib/settings.svelte.ts';

const { toasts } = vi.hoisted(() => ({
	toasts: { ok: vi.fn(), info: vi.fn(), error: vi.fn() }
}));
vi.mock('#lib/toast.svelte.ts', () => ({ toasts }));

import { pendingSpawns } from '#lib/pendingSpawns.svelte.ts';
import NotificationBell from './NotificationBell.svelte';
import { m } from '#lib/paraglide/messages.js';

const dialogButton = (label: string) =>
	[...document.querySelectorAll<HTMLButtonElement>('dialog[open] button')].find(
		(b) => b.textContent?.trim() === label
	);

const NOW = new Date().toISOString();

function notice(id: string, over: Partial<Notice> = {}): Notice {
	return {
		id,
		user_id: 'u-1',
		kind: 'approval',
		severity: 'high',
		session_id: null,
		machine_id: null,
		subject_kind: null,
		subject_id: null,
		collapse_key: null,
		title: `Release ${id}?`,
		body: 'ship it',
		tags: null,
		actions: [{ id: 'approve', label: 'Approve' }],
		state: 'delivered',
		repeat_count: 1,
		decision: null,
		decision_note: null,
		acted_channel: null,
		acted_by: null,
		resolved_reason: null,
		created_at: NOW,
		updated_at: NOW,
		read_at: null,
		acted_at: null,
		resolved_at: null,
		expires_at: null,
		...over
	};
}

let comp: ReturnType<typeof mount> | null = null;
afterEach(async () => {
	if (comp) await unmount(comp);
	comp = null;
	document.body.replaceChildren();
	vi.clearAllMocks();
	vi.unstubAllGlobals();
	vi.restoreAllMocks();
});

const due = (id: string, over: Partial<WaitingItem> = {}): WaitingItem => ({
	kind: 'user_action',
	ref_id: id,
	session_id: 's-1',
	session_label: 'shop',
	title: `Plug ${id}`,
	detail: 'the blue one',
	cut: false,
	blocking: false,
	created_at: NOW,
	...over
});

function waitingFor(items: WaitingItem[], api: Partial<WaitingApi> = {}) {
	const store = new WaitingStore({
		list: async () => ({ items }),
		permission: vi.fn(() => true),
		tick: vi.fn(async () => ({})),
		pick: vi.fn(async () => ({ applied: true, sent: true })),
		approve: vi.fn(async () => ({})),
		...api
	});
	store.items = items;
	return store;
}

function setup(
	api: Partial<NotificationApi>,
	extra: Notice[] = [],
	redispatch: (record: string) => Promise<unknown> = vi.fn(async () => ({})),
	waiting: WaitingStore = waitingFor([]),
	settleMs = 0
) {
	const store: NotificationStore = new NotificationStore({
		list: vi.fn(async (): Promise<NotificationList> => ({
			notifications: store.items,
			unread: store.unread,
			has_more: false
		})),
		read: vi.fn(),
		act: vi.fn(),
		dismiss: vi.fn(),
		clearAll: vi.fn(),
		...api
	});
	store.upsert(notice('a'));
	store.upsert(notice('b', { state: 'read' }));
	for (const n of extra) store.upsert(n);
	store.setUnread(1);
	comp = mount(NotificationBell, { target: document.body, props: { store, redispatch, waiting, settleMs } });
	flushSync();
	return store;
}

async function openPanel() {
	const panel = document.querySelector('[popover]') as HTMLElement;
	panel.dispatchEvent(Object.assign(new Event('toggle'), { newState: 'open' }));
	flushSync();
	await tick();
	flushSync();
}

const dismissButton = (id: string) =>
	document.querySelector(`[data-id="${id}"] .notif-dismiss button`) as HTMLElement;

const resolved = (id: string, decision: string) => ({
	notification: notice(id, { state: decision === 'expired' ? 'expired' : 'resolved', decision }),
	applied: true
});

const clearButton = () =>
	[...document.querySelectorAll<HTMLButtonElement>('button')].find(
		(b) => b.getAttribute('aria-label') === m.notif_clear_all()
	);


const trigger = () => document.querySelector('[aria-haspopup="dialog"]') as HTMLElement;

describe('NotificationBell', () => {
	it('counts what waits for the user on the bell, not the unread news', () => {
		const waiting = waitingFor([due('x'), due('y'), due('z')]);
		setup({}, [], undefined, waiting);
		expect(trigger().textContent).toContain('3');
		waiting.items = [];
		flushSync();
		expect(trigger().textContent?.trim()).toBe('');
	});

	it('marks unread news with a dot only while nothing waits', () => {
		const waiting = waitingFor([due('x')]);
		setup({}, [], undefined, waiting);
		expect(trigger().getAttribute('aria-label')).not.toContain(m.waiting_bell_news());
		waiting.items = [];
		flushSync();
		expect(trigger().getAttribute('aria-label')).toContain(m.waiting_bell_news());
	});

	it('is one list: what waits on top under its heading, everything else below', async () => {
		setup({}, [], undefined, waitingFor([due('x')]));
		await openPanel();
		expect(document.querySelector('[role="tab"]')).toBeNull();
		const text = document.body.textContent ?? '';
		expect(text.indexOf(m.waiting_group())).toBeLessThan(text.indexOf('Plug x'));
		expect(text.indexOf('Plug x')).toBeLessThan(text.indexOf('Release a?'));
	});

	it('says nothing about waiting when nothing waits', async () => {
		setup({}, [], undefined, waitingFor([]));
		await openPanel();
		expect(document.body.textContent).not.toContain(m.waiting_group());
		expect(document.body.textContent).toContain('Release a?');
	});

	it('lists what waits once, not again as its notice', async () => {
		const asked = notice('n', { subject_kind: 'user_action', subject_id: 'x', title: 'Plug x' });
		setup({}, [asked], undefined, waitingFor([due('x'), due('a', { kind: 'approval' })]));
		await openPanel();
		const shown = [...document.querySelectorAll<HTMLElement>('[data-id]')].map((e) => e.dataset.id);
		expect(shown.filter((id) => !id?.includes(':'))).toEqual(['b']);
		expect(order().sort()).toEqual(['a', 'x']);
	});

	it('offers no answer to a prompt whose machine is away', async () => {
		const asked = notice('n', {
			kind: 'needs_input',
			subject_kind: 'permission',
			subject_id: 'perm-1',
			title: 'Approval needed: shop',
			actions: [
				{ id: 'allow', label: 'Allow' },
				{ id: 'deny', label: 'Deny' }
			]
		});
		const waiting = waitingFor([]);
		setup({}, [asked], undefined, waiting);
		await openPanel();
		expect(document.body.textContent).not.toContain('Approval needed: shop');
		expect(document.querySelector('[data-action="allow"]')).toBeNull();
		waiting.items = [due('perm-1', { kind: 'permission' })];
		flushSync();
		expect(order(), 'it is back with its machine').toEqual(['perm-1']);
	});

	it.each([
		['answered elsewhere before', { applied: false, sent: false }, m.user_actions_already_answered(), m.waiting_settled()],
		['of a session that is over', { applied: true, sent: false }, m.user_actions_kept(), 'Yes'],
		['that goes to the agent', { applied: true, sent: true }, null, 'Yes']
	])('says what became of the choice for an item %s', async (_, given, said, row) => {
		const options = ['Yes', 'No'].map((name, n) => ({ option_id: String(n), name, kind: 'pick' }));
		const item = due('x', { title: 'Ship it?', detail: undefined, options });
		const waiting = waitingFor([item], { pick: vi.fn(async () => given) });
		setup({}, [], undefined, waiting);
		await openPanel();
		(document.querySelector('[data-action="pick:0"]') as HTMLElement).click();
		await vi.waitFor(() => expect(waiting.count).toBe(0));
		flushSync();
		if (said) expect(toasts.info).toHaveBeenCalledExactlyOnceWith(said);
		else expect(toasts.info).not.toHaveBeenCalled();
		expect(document.body.textContent).toContain(row);
	});

	it('answers a waiting item in place', async () => {
		const tickAction = vi.fn(async () => ({}));
		const waiting = waitingFor([due('x')], { tick: tickAction });
		setup({}, [], undefined, waiting);
		await openPanel();
		(document.querySelector('[data-action="done"]') as HTMLElement).click();
		await vi.waitFor(() => expect(waiting.count).toBe(0));
		expect(tickAction).toHaveBeenCalledWith('s-1', 'x', 'done');
		expect(toasts.error).not.toHaveBeenCalled();
	});

	const button = (row: string, action: string) =>
		document.querySelector(`[data-id*=":${row}:"] [data-action="${action}"]`) as HTMLElement | null;
	const order = () =>
		[...document.querySelectorAll<HTMLElement>('[data-id*=":"]')].map(
			(e) => e.dataset.id?.split(':')[2]
		);

	it('keeps every row in its place while the panel is open', async () => {
		const waiting = waitingFor([due('x'), due('y')]);
		setup({}, [], undefined, waiting);
		await openPanel();
		button('x', 'done')?.click();
		await vi.waitFor(() => expect(waiting.count).toBe(1));
		flushSync();
		expect(order()).toEqual(['x', 'y']);
		expect(button('x', 'done'), 'an answered row has no buttons').toBeNull();
		expect(document.body.textContent).toContain(m.waiting_answered({ answer: m.waiting_done() }));
		waiting.items = [due('new'), ...waiting.items];
		flushSync();
		expect(order(), 'an arrival goes on top').toEqual(['new', 'x', 'y']);
	});

	it('ignores a press aimed before an arrival moved the rows', async () => {
		const tickAction = vi.fn(async () => ({}));
		const waiting = waitingFor([due('x')], { tick: tickAction });
		let now = 10_000;
		vi.spyOn(performance, 'now').mockImplementation(() => now);
		setup({}, [], undefined, waiting, 600);
		await openPanel();
		now += 1000;
		button('x', 'done')?.click();
		await vi.waitFor(() => expect(waiting.count).toBe(0));
		flushSync();
		expect(order(), 'the answered row stays').toEqual(['x']);
		now += 1000;
		waiting.items = [due('new')];
		flushSync();
		expect(order()).toEqual(['new', 'x']);
		button('new', 'done')?.click();
		await tick();
		expect(tickAction).toHaveBeenCalledTimes(1);
	});

	it('one double press answers one row, and a press aimed before rows moved answers none', async () => {
		const permission = vi.fn(() => true);
		const waiting = waitingFor([due('x', { kind: 'permission' }), due('y', { kind: 'permission' })], {
			permission
		});
		let now = 10_000;
		vi.spyOn(performance, 'now').mockImplementation(() => now);
		setup({}, [], undefined, waiting, 600);
		await openPanel();
		now += 1000;
		button('x', 'allow')?.click();
		await vi.waitFor(() => expect(waiting.count).toBe(1));
		flushSync();
		now += 250;
		button('y', 'allow')?.click();
		await tick();
		expect(permission).toHaveBeenCalledTimes(1);
		const stray = new MouseEvent('click', { bubbles: true, cancelable: true });
		document.querySelector('[data-id*=":y:"] a')?.dispatchEvent(stray);
		expect(stray.defaultPrevented, 'nor does it open a session').toBe(true);
		now += 1000;
		button('y', 'allow')?.click();
		await vi.waitFor(() => expect(permission).toHaveBeenCalledTimes(2));
	});

	it('approves nothing while part of its text is hidden', async () => {
		const permission = vi.fn(() => true);
		setup({}, [], undefined, waitingFor([due('x', { kind: 'permission' })], { permission }));
		await openPanel();
		const text = document.querySelector('[data-id*=":x:"] p') as HTMLElement;
		const height = vi.spyOn(text, 'scrollHeight', 'get').mockReturnValue(80);
		button('x', 'allow')?.click();
		await tick();
		expect(permission).not.toHaveBeenCalled();
		expect(toasts.info).toHaveBeenCalledWith(m.waiting_read_first());
		height.mockReturnValue(0);
		button('x', 'allow')?.click();
		await vi.waitFor(() => expect(permission).toHaveBeenCalledTimes(1));
	});

	it('marks the notice of a waiting item as read once it was seen', async () => {
		const asked = notice('n', { subject_kind: 'user_action', subject_id: 'x', title: 'Plug x' });
		setup({}, [asked], undefined, waitingFor([due('x')]));
		await openPanel();
		expect(document.querySelector('[data-id*=":x:"]')?.hasAttribute('data-unread')).toBe(true);
	});

	it('says so when an answer could not be sent', async () => {
		const waiting = waitingFor([due('p', { kind: 'permission' })], { permission: () => false });
		setup({}, [], undefined, waiting);
		await openPanel();
		(document.querySelector('[data-action="allow"]') as HTMLElement).click();
		await vi.waitFor(() => expect(toasts.error).toHaveBeenCalledWith(m.waiting_not_sent()));
		expect(waiting.count).toBe(1);
	});

	it('lists the open notices once opened', async () => {
		setup({});
		await openPanel();
		expect(document.body.textContent).toContain('Release a?');
		expect(document.body.textContent).toContain('Release b?');
	});

	it('answers from the web and says so when another channel won', async () => {
		const won = notice('a', { state: 'acted', decision: 'approve', acted_channel: 'ntfy' });
		const act = vi.fn(async () => ({ notification: won, applied: false }));
		setup({ act });
		await openPanel();
		const button = document.querySelector('[data-id="a"] [data-action="approve"]') as HTMLElement;
		button.click();
		await vi.waitFor(() => expect(toasts.info).toHaveBeenCalled());
		expect(act).toHaveBeenCalledWith('a', { action: 'approve', note: null, channel: 'web' });
		expect(toasts.info.mock.calls[0][0]).toContain('approve via ntfy');
		expect(toasts.error).not.toHaveBeenCalled();
	});

	it('puts the clear-all trash in the header instead of mark all read', async () => {
		setup({});
		await openPanel();
		const head = document.querySelector('.nc-head') as HTMLElement;
		const labels = [...head.querySelectorAll('button')].map(
			(b) => b.getAttribute('aria-label') ?? b.textContent?.trim()
		);
		expect(labels).toContain(m.notif_clear_all());
		expect(labels).not.toContain('Mark all read');
		expect(document.body.textContent).not.toContain('Mark all read');
	});

	it('links the notification history on the activity page and closes on the way', async () => {
		setup({});
		await openPanel();
		const link = [...document.querySelectorAll<HTMLAnchorElement>('a')].find(
			(a) => a.textContent?.trim() === m.composer_voice_notif_history()
		);
		expect(link?.getAttribute('href')).toBe('/activity?kind=notification');
		expect(trigger().getAttribute('aria-expanded')).toBe('true');
		link?.addEventListener('click', (e) => e.preventDefault());
		link?.click();
		flushSync();
		expect(trigger().getAttribute('aria-expanded')).toBe('false');
	});

	it('shows an open link only on a notice with a target, anchored to its message', async () => {
		const anchored = notice('t', { session_id: 's-7', anchor_seq: 42, actions: [] });
		setup({}, [anchored]);
		await openPanel();
		const link = document.querySelector('[data-id="t"] a.notif-title') as HTMLAnchorElement;
		expect(link.getAttribute('href')).toBe('/sessions?session=s-7&seq=42');
		expect(document.querySelector('[data-id="a"] a.notif-title'), 'no target, no link').toBeNull();
	});

	it('re-dispatches a failed dispatch from its notice, not through the notice API', async () => {
		const failed = notice('f', {
			kind: 'dispatch_failed',
			severity: 'critical',
			subject_kind: 'dispatch',
			subject_id: 'd-1',
			actions: []
		});
		const act = vi.fn();
		const redispatch = vi.fn(async () => ({}));
		setup({ act }, [failed], redispatch);
		await openPanel();
		const link = document.querySelector('[data-id="f"] a.notif-title') as HTMLAnchorElement;
		expect(link.getAttribute('href')).toBe('/dispatch-failures?record=d-1');
		(document.querySelector('[data-id="f"] [data-action="redispatch"]') as HTMLElement).click();
		await vi.waitFor(() => expect(toasts.ok).toHaveBeenCalled());
		expect(redispatch).toHaveBeenCalledWith('d-1');
		expect(act).not.toHaveBeenCalled();
	});

	it('dismisses a notice nobody waits on without asking', async () => {
		const dismiss = vi.fn(async () => resolved('a', 'dismissed'));
		const store = setup({ dismiss });
		await openPanel();
		dismissButton('a').click();
		await vi.waitFor(() => expect(store.items.map((n) => n.id)).not.toContain('a'));
		expect(dismiss).toHaveBeenCalledTimes(1);
		expect(dismiss).toHaveBeenCalledWith('a', false);
		expect(document.querySelector('dialog[open] [data-tsu="ConfirmModal"]')).toBeNull();
		expect(toasts.error).not.toHaveBeenCalled();
	});

	it('asks before expiring a notice a session still waits on', async () => {
		const dismiss = vi.fn(async (id: string, confirm?: boolean) => {
			if (!confirm) throw new ApiError(409, 'a run is waiting on this');
			return resolved(id, 'expired');
		});
		const store = setup({ dismiss });
		await openPanel();
		dismissButton('a').click();
		await vi.waitFor(() => expect(dialogButton(m.notif_dismiss_anyway())).toBeTruthy());
		expect(dismiss).toHaveBeenCalledTimes(1);
		dialogButton(m.notif_dismiss_anyway())?.click();
		await vi.waitFor(() => expect(dismiss).toHaveBeenCalledTimes(2));
		expect(dismiss.mock.calls.map((c) => c[1])).toEqual([false, true]);
		await vi.waitFor(() => expect(store.items.map((n) => n.id)).not.toContain('a'));
		expect(toasts.error).not.toHaveBeenCalled();
		expect(toasts.info).not.toHaveBeenCalled();
	});

	it('says so when the server does not apply a dismiss', async () => {
		const dismiss = vi.fn(async () => ({ notification: notice('a', { state: 'read' }), applied: false }));
		const store = setup({ dismiss });
		await openPanel();
		dismissButton('a').click();
		await vi.waitFor(() => expect(toasts.error).toHaveBeenCalled());
		expect(toasts.error).toHaveBeenCalledWith(m.notif_clear_dismiss_refused({ state: 'read' }));
		expect(store.items.map((n) => n.id)).toContain('a');
	});

	it('the trash clears every notice in one request', async () => {
		const clearAll = vi.fn(async () => ({ cleared: 2, kept: 0, unread: 0 }));
		const store = setup({ clearAll });
		await openPanel();
		clearButton()?.click();
		await vi.waitFor(() => expect(store.items).toEqual([]));
		flushSync();
		expect(clearAll).toHaveBeenCalledOnce();
		expect(clearAll).toHaveBeenCalledWith(false);
		expect(store.unread).toBe(0);
		expect(trigger().textContent).not.toContain('1');
		expect(document.querySelector('[data-id="a"]')).toBeNull();
		expect(clearButton()?.disabled).toBe(true);
		expect(toasts.error).not.toHaveBeenCalled();
	});

	it('asks once before clearing the notices a session waits on', async () => {
		const clearAll = vi.fn(async (confirm?: boolean) =>
			confirm ? { cleared: 1, kept: 0, unread: 0 } : { cleared: 1, kept: 1, unread: 1 }
		);
		const store = setup({ clearAll });
		await openPanel();
		clearButton()?.click();
		await vi.waitFor(() => expect(dialogButton(m.notif_clear_anyway())).toBeTruthy());
		expect(document.body.textContent).toContain(m.notif_clear_blocking({ count: 1 }));
		dialogButton(m.notif_clear_anyway())?.click();
		await vi.waitFor(() => expect(clearAll).toHaveBeenCalledTimes(2));
		expect(clearAll.mock.calls.map((c) => c[0])).toEqual([false, true]);
		await vi.waitFor(() => expect(store.items).toEqual([]));
		expect(toasts.info).not.toHaveBeenCalled();
	});

	it('says how many it kept when clearing them is declined', async () => {
		const clearAll = vi.fn(async () => ({ cleared: 1, kept: 1, unread: 1 }));
		setup({ clearAll });
		await openPanel();
		clearButton()?.click();
		await vi.waitFor(() => expect(dialogButton(m.common_cancel())).toBeTruthy());
		dialogButton(m.common_cancel())?.click();
		await vi.waitFor(() => expect(toasts.info).toHaveBeenCalledWith(m.notif_clear_kept({ count: 1 })));
		expect(clearAll).toHaveBeenCalledOnce();
	});

	it('keeps a waited-on notice when the confirm is declined', async () => {
		const dismiss = vi.fn(async () => Promise.reject(new ApiError(409, 'waiting')));
		const store = setup({ dismiss });
		await openPanel();
		dismissButton('a').click();
		await vi.waitFor(() => expect(dialogButton(m.common_cancel())).toBeTruthy());
		dialogButton(m.common_cancel())?.click();
		await tick();
		expect(dismiss).toHaveBeenCalledTimes(1);
		expect(store.items.map((n) => n.id)).toContain('a');
		expect(toasts.error).not.toHaveBeenCalled();
	});
});

describe('desktop notifications switch', () => {
	const toggle = () =>
		document.querySelector('[data-tsu="NotificationCenter"] [role="switch"]') as HTMLButtonElement | null;

	afterEach(async () => {
		await settings.setNotifyEnabled(false);
	});

	it('sits in the open panel, reflecting the setting', async () => {
		setup({});
		await openPanel();
		const sw = toggle();
		expect(sw).not.toBeNull();
		expect(document.querySelector('[data-tsu="NotificationCenter"]')?.textContent).toContain(m.notif_desktop_toggle());
		expect(sw?.getAttribute('aria-checked')).toBe('false');
	});

	it('turns desktop notifications on once the browser grants them', async () => {
		vi.stubGlobal('Notification', { permission: 'default', requestPermission: vi.fn(async () => 'granted') });
		setup({});
		await openPanel();
		toggle()?.click();
		await vi.waitFor(() => expect(settings.notifyEnabled).toBe(true));
		flushSync();
		expect(toggle()?.getAttribute('aria-checked')).toBe('true');
		expect(toasts.ok).toHaveBeenCalledWith(m.nav_notify_on());
	});

	it('stays off when the browser blocks them', async () => {
		vi.stubGlobal('Notification', { permission: 'default', requestPermission: vi.fn(async () => 'denied') });
		setup({});
		await openPanel();
		toggle()?.click();
		await vi.waitFor(() => expect(toasts.error).toHaveBeenCalledWith(m.nav_notify_blocked()));
		flushSync();
		expect(settings.notifyEnabled).toBe(false);
		expect(toggle()?.getAttribute('aria-checked')).toBe('false');
	});

	it('mutes them when on', async () => {
		vi.stubGlobal('Notification', { permission: 'granted', requestPermission: vi.fn(async () => 'granted') });
		await settings.setNotifyEnabled(true);
		expect(notify.enabled).toBe(true);
		setup({});
		await openPanel();
		expect(toggle()?.getAttribute('aria-checked')).toBe('true');
		toggle()?.click();
		await vi.waitFor(() => expect(settings.notifyEnabled).toBe(false));
		flushSync();
		expect(toggle()?.getAttribute('aria-checked')).toBe('false');
		expect(toasts.info).toHaveBeenCalledWith(m.nav_notify_off());
	});
});

it('says that a session did not start, counts it, and lets it be dismissed', async () => {
	pendingSpawns.add({ commandId: 'c1', sessionId: 's1', machineId: 'm', name: 'Fix the build', workingDir: '/w' });
	setup({});
	const badge = () => document.querySelector('[data-tsu="NotificationCenter"] [aria-haspopup="dialog"]')?.textContent;
	expect(badge()).not.toContain('1');
	pendingSpawns.resolve('c1', false, 'the folder is gone');
	flushSync();
	expect(badge()).toContain('1');
	await openPanel();
	const row = document.querySelector<HTMLElement>('[data-id="start:c1"]');
	expect(row?.textContent).toContain('Fix the build did not start');
	expect(row?.textContent).toContain('the folder is gone');
	row?.querySelector<HTMLButtonElement>('[aria-label*="ismiss"]')?.click();
	flushSync();
	expect(pendingSpawns.items).toEqual([]);
});
