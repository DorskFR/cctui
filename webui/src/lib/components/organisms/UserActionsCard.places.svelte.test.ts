// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { UserAction } from '@bindings/UserAction';
import UserActionsCard from './UserActionsCard.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	localStorage.clear();
	vi.useRealTimers();
});

const item = (n: number, over: Partial<UserAction> = {}): UserAction => ({
	id: `q${n}`,
	title: `Question ${n}`,
	detail: null,
	kind: 'decision',
	blocking: false,
	status: 'open',
	note: null,
	created_at: `2026-12-31T10:0${n}:00Z`,
	resolved_at: null,
	resolved_by: null,
	options: [{ label: 'Yes' }, { label: 'No' }],
	...over
});

const props = $state({
	actions: [] as UserAction[],
	interactive: true,
	undoMs: 6000,
	scope: undefined as string | undefined,
	ontick: () => {},
	onanswer: async () => ({ session_id: 's', items: [], applied: true, sent: true }),
	onundo: async () => ({ session_id: 's', items: [], applied: true, sent: false })
});

function show(actions: UserAction[], scope?: string) {
	vi.useFakeTimers();
	props.actions = actions;
	props.scope = scope;
	comp = mount(UserActionsCard, { target: document.body, props });
	flushSync();
}
const set = (n: number, over: Partial<UserAction>) => {
	props.actions = props.actions.map((a) => (a.id === `q${n}` ? { ...a, ...over } : a));
	flushSync();
};
const rows = () => [...document.querySelectorAll('[data-ua-row] [data-ua-title]')].map((e) => e.textContent?.trim());
const row = (n: number) => document.querySelectorAll<HTMLElement>('[data-ua-row]')[n - 1];
const count = () => document.querySelector('.ua-head')?.textContent;

describe('an answered question while the list is open', () => {
	const ALL = ['Question 1', 'Question 2', 'Question 3'];
	const given = { status: 'done', note: 'Yes', undo_until: '2026-12-31T10:10:00Z' } as const;

	it('keeps its place after Undo is over, says its answer and is not counted', () => {
		show([item(1), item(2), item(3)]);
		set(1, given);
		expect(row(1).textContent).toContain('Undo');
		expect(count()).toContain('3');
		vi.advanceTimersByTime(7000);
		flushSync();
		expect(rows()).toEqual(ALL);
		expect(row(1).textContent).toContain('Your answer: Yes');
		expect(row(1).textContent).not.toContain('Undo');
		expect(row(1).querySelector('[data-ua-options]')).toBeNull();
		expect(count()).toContain('2');
	});

	it('stays ticked or dropped where it was', () => {
		show([item(1, { options: undefined }), item(2), item(3)]);
		set(1, { status: 'done' });
		set(2, { status: 'dropped' });
		expect(rows()).toEqual(ALL);
		const box = row(1).querySelector('input')!;
		expect([box.checked, box.disabled]).toEqual([true, true]);
		expect(row(2).querySelector('[data-ua-options]')).toBeNull();
	});

	it('is gone from the open ones when the list is opened again, and with the last of them', () => {
		show([item(1), item(2)], 'session-places');
		const head = document.querySelector<HTMLButtonElement>('button[aria-expanded]')!;
		if (head.getAttribute('aria-expanded') !== 'true') head.click();
		flushSync();
		set(1, { status: 'done', note: 'Yes' });
		expect(rows()).toEqual(['Question 1', 'Question 2']);
		head.click();
		flushSync();
		head.click();
		flushSync();
		expect(rows()).toEqual(['Question 2']);
		set(2, { status: 'done', note: 'No' });
		expect(document.querySelector('[data-ua-row]')).toBeNull();
	});
});
