// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { SessionListItem } from '@bindings/SessionListItem';
import { composerKey, drafts } from '#lib/drafts.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { SessionActions, type SessionActionApi } from './sessionActions.svelte';

const sends = vi.hoisted(() => ({ stopSending: vi.fn(), clearDelivery: vi.fn() }));
vi.mock('#lib/ws.svelte.ts', () => ({ ws: sends }));

const WORDS = 'half a thought';
const unarchive = vi.fn(async () => {});

async function archived() {
	drafts.set(composerKey('s1'), WORDS);
	const sa = new SessionActions({
		id: () => 's1',
		session: () => ({ id: 's1' }) as SessionListItem,
		events: () => [],
		view: () => ({}) as never,
		actions: { archive: async () => {}, unarchive } as unknown as SessionActionApi,
		onclose: () => {}
	});
	await sa.archive();
}

beforeEach(() => {
	vi.useFakeTimers();
	toasts.reset();
	vi.clearAllMocks();
	localStorage.clear();
});
afterEach(() => void vi.useRealTimers());

describe('an archived session', () => {
	it('gives back what was being written when the archive is undone', async () => {
		await archived();
		expect(sends.stopSending, 'nothing is sent to it meanwhile').toHaveBeenCalledOnce();
		expect(drafts.get(composerKey('s1'))).toBe(WORDS);
		await toasts.items[0].action?.run();
		await vi.advanceTimersByTimeAsync(30_000);
		expect(unarchive).toHaveBeenCalledWith('s1');
		expect(drafts.get(composerKey('s1'))).toBe(WORDS);
		expect(sends.clearDelivery).not.toHaveBeenCalled();
	});

	it('is forgotten here once the Undo is gone', async () => {
		await archived();
		await vi.advanceTimersByTimeAsync(5_000);
		expect(drafts.get(composerKey('s1')), 'the Undo is still there').toBe(WORDS);
		await vi.advanceTimersByTimeAsync(30_000);
		expect(drafts.get(composerKey('s1'))).toBe('');
		expect(sends.clearDelivery).toHaveBeenCalledWith('s1');
	});
});
