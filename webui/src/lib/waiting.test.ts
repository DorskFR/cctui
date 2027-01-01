// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { WaitingItem } from '@bindings/WaitingItem';
import {
	WaitingStore,
	heldFor,
	waitingActions,
	waitingHref,
	waitingId,
	waitingRow,
	type WaitingApi
} from './waiting.svelte.ts';

const item = (over: Partial<WaitingItem> = {}): WaitingItem => ({
	kind: 'permission',
	ref_id: 'r1',
	session_id: 's1',
	session_label: 'shop',
	title: 'Bash',
	detail: 'git push',
	cut: false,
	blocking: true,
	created_at: '2026-12-23T01:00:00Z',
	...over
});

function setup(items: WaitingItem[], over: Partial<WaitingApi> = {}) {
	const api: WaitingApi = {
		list: vi.fn(async () => ({ items })),
		permission: vi.fn(() => true),
		tick: vi.fn(async () => ({})),
		pick: vi.fn(async () => ({ applied: true, sent: true })),
		approve: vi.fn(async () => ({})),
		...over
	};
	return { api, store: new WaitingStore(api) };
}

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

describe('what a row offers', () => {
	const ids = (i: WaitingItem) => waitingActions(i).map((a) => a.id);

	it('a held message leads to its session and is decided there, oldest first', () => {
		const at = (created_at: string, session_id = 's1') =>
			item({ kind: 'held_message', session_id, created_at });
		const [late, early, other] = [at('2026-12-24T10:00:00Z'), at('2026-12-24T09:00:00Z'), at('2026-12-24T08:00:00Z', 's2')];
		expect(ids(late)).toEqual([]);
		expect(heldFor([late, early, other, item({ kind: 'approval', session_id: 's1' })], 's1')).toEqual([early, late]);
	});

	it('answers a permission, an action and an approval in place', () => {
		expect(ids(item())).toEqual(['allow', 'deny']);
		expect(ids(item({ kind: 'user_action' }))).toEqual(['done', 'dropped']);
		expect(ids(item({ kind: 'approval' }))).toEqual(['approve', 'reject']);
	});

	const choice = (names: string[], kind = 'pick', over: Partial<WaitingItem> = {}) =>
		item({
			kind: 'user_action',
			title: 'Ship it?',
			detail: undefined,
			options: names.map((name, at) => ({ option_id: String(at), name, kind })),
			...over
		});

	it('answers a short question with two choices in place, any other on its card', () => {
		expect(waitingActions(choice(['Yes', 'No']))).toEqual([
			{ id: 'pick:0', label: 'Yes' },
			{ id: 'pick:1', label: 'No' }
		]);
		expect(ids(choice(['A', 'B', 'C']))).toEqual([]);
		expect(ids(choice(['A', 'B'], 'pick_many'))).toEqual([]);
		expect(ids(choice(['Yes', 'No'], 'pick', { detail: 'It deletes the old files on every machine.' }))).toEqual([]);
	});

	it('sends the choice, not a tick', async () => {
		const asked = choice(['Yes', 'No'], 'pick', { ref_id: 'a1' });
		const { api, store } = setup([asked]);
		store.items = [asked];
		expect(await store.answer(waitingId(asked), 'pick:1')).toBe(true);
		expect(api.pick).toHaveBeenCalledWith('s1', 'a1', 1);
		expect(api.tick).not.toHaveBeenCalled();
	});

	it('never approves a text that is partly hidden', () => {
		expect(ids(item({ kind: 'approval', detail: 'a '.repeat(60) }))).toEqual([]);
	});

	it('puts the plain yes and the no first', () => {
		const options = ['allow_always', 'allow_once', 'reject_always', 'reject_once'].map((kind) => ({
			option_id: kind,
			name: kind,
			kind
		}));
		expect(ids(item({ options })).slice(0, 2)).toEqual(['option:allow_once', 'option:reject_once']);
	});

	it('never offers to allow what it does not show whole', () => {
		expect(ids(item({ cut: true }))).toEqual([]);
		expect(ids(item({ detail: undefined }))).toEqual([]);
		expect(ids(item({ detail: `git push ${'x'.repeat(80)}` }))).toEqual([]);
		expect(ids(item({ detail: 'ls\nrm -rf /' }))).toEqual([]);
		expect(ids(item({ detail: `echo ${'安'.repeat(41)} && rm -rf ~` }))).toEqual([]);
		expect(ids(item({ detail: `echo ${'W'.repeat(41)} && rm -rf ~` }))).toEqual([]);
	});

	it('sends the rest to where it can be read', () => {
		for (const kind of ['question', 'plan', 'trust', 'context', 'link_message'] as const)
			expect(ids(item({ kind }))).toEqual([]);
		expect(waitingHref(item({ kind: 'plan' }))).toBe('/sessions?session=s1');
		expect(waitingHref(item({ kind: 'context', ref_id: 'c1' }))).toBe('/context?review=c1');
		expect(waitingHref(item({ kind: 'link_message', session_id: undefined }))).toBe('/sessions');
	});

	it('names the kind, the session and what is asked', () => {
		const row = waitingRow(item());
		expect(row.title).toBe('Permission · shop');
		expect(row.text).toBe('Bash: git push');
		const left = waitingRow(item({ kind: 'user_action', archived: true }));
		expect(left.title).toContain('shop · archived');
		expect(row.icon).not.toBe(waitingRow(item({ kind: 'question' })).icon);
	});
});

describe('answering', () => {
	it('allows and denies the request of that session', async () => {
		const { api, store } = setup([item(), item({ ref_id: 'r2' })]);
		await store.load();
		expect(await store.answer(waitingId(item()), 'allow')).toBe(true);
		expect(await store.answer(waitingId(item({ ref_id: 'r2' })), 'deny')).toBe(true);
		expect(api.permission).toHaveBeenNthCalledWith(1, 's1', 'r1', true, undefined);
		expect(api.permission).toHaveBeenNthCalledWith(2, 's1', 'r2', false, undefined);
		expect(store.count).toBe(0);
	});

	it('answers with the choice the agent offered', async () => {
		const asked = item({
			options: [
				{ option_id: 'once', name: 'Once', kind: 'allow_once' },
				{ option_id: 'never', name: 'Never', kind: 'reject_always' }
			]
		});
		const { api, store } = setup([asked]);
		await store.load();
		await store.answer(waitingId(asked), 'option:never');
		expect(api.permission).toHaveBeenCalledWith('s1', 'r1', false, 'never');
	});

	it('keeps an item whose answer was not sent', async () => {
		const { store } = setup([item()], { permission: () => false });
		await store.load();
		expect(await store.answer(waitingId(item()), 'allow')).toBe(false);
		expect(store.count).toBe(1);

		const failing = setup([item({ kind: 'approval' })], {
			approve: async () => {
				throw new Error('offline');
			}
		});
		await failing.store.load();
		await expect(
			failing.store.answer(waitingId(item({ kind: 'approval' })), 'approve')
		).rejects.toThrow('offline');
		expect(failing.store.count).toBe(1);
	});
});

describe('an answer that did not arrive', () => {
	it('brings the item back and says so, but not while the answer is on its way', async () => {
		const { store } = setup([item()]);
		const undelivered = vi.fn();
		store.onundelivered = undelivered;
		await store.load();
		await store.answer(waitingId(item()), 'allow');
		await vi.advanceTimersByTimeAsync(400);
		expect(store.count, 'still on its way').toBe(0);
		expect(undelivered).not.toHaveBeenCalled();
		await vi.advanceTimersByTimeAsync(7000);
		expect(store.count).toBe(1);
		expect(undelivered).toHaveBeenCalledTimes(1);
	});

	it('takes a prompt raised again under the same id for a new one', async () => {
		const items = [item()];
		const { store } = setup(items);
		await store.load();
		await store.answer(waitingId(item()), 'allow');
		items[0] = item({ created_at: '2026-12-23T02:00:00Z', detail: 'rm -rf build' });
		await store.load();
		expect(store.items.map((i) => i.detail)).toEqual(['rm -rf build']);
	});
});

describe('staying current', () => {
	it('turns a burst of changes into one request', async () => {
		const { api, store } = setup([item()]);
		let changed = () => {};
		const stop = store.connect({
			onWaitingChanged: (cb) => {
				changed = cb;
				return () => {};
			}
		});
		changed();
		changed();
		changed();
		await vi.advanceTimersByTimeAsync(400);
		expect(api.list).toHaveBeenCalledTimes(1);
		expect(store.count).toBe(1);
		stop();
	});

	it('ignores an older reply that arrives late', async () => {
		const replies: ((items: WaitingItem[]) => void)[] = [];
		const { store } = setup([], {
			list: () => new Promise((r) => replies.push((items) => r({ items })))
		});
		const first = store.load();
		const second = store.load();
		replies[1]([]);
		await second;
		replies[0]([item()]);
		await first;
		expect(store.count).toBe(0);
	});

	it('shows nothing when the server does not know the list', async () => {
		const { store } = setup([], { list: async () => null as never });
		await store.load();
		expect(store.count).toBe(0);
	});
});
