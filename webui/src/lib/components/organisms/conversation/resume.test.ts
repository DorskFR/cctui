import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { SessionListItem } from '@bindings/SessionListItem';
import { CommandWaiters } from '#lib/ws/commands.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { SessionActions, type SessionActionApi } from './sessionActions.svelte';

const waiters = vi.hoisted(() => ({ current: null as CommandWaiters | null }));
vi.mock('#lib/ws.svelte.ts', () => ({
	ws: {
		awaitCommand: (id: string, ms?: number) => waiters.current!.awaitCommand(id, ms),
		clearDelivery: () => {}
	}
}));

const shown = () => toasts.items.map((t) => t.message);

function resuming(answer: { command_id: string } | undefined) {
	const onclose = vi.fn();
	const sa = new SessionActions({
		id: () => 's1',
		session: () => ({ id: 's1' }) as SessionListItem,
		events: () => [],
		view: () => ({}) as never,
		actions: { resume: async () => answer } as unknown as SessionActionApi,
		onclose
	});
	return { done: sa.resume(), onclose };
}

describe('resume', () => {
	beforeEach(() => {
		toasts.reset();
		waiters.current = new CommandWaiters();
	});

	it('says why a session did not come back, even when the refusal is first', async () => {
		waiters.current!.resolveCommand('c1', { ok: false, error: 'no such thread' });
		const { done, onclose } = resuming({ command_id: 'c1' });
		await done;
		expect(shown()).toContain('Resume failed: no such thread');
		expect(shown()).not.toContain('Session resumed');
		expect(onclose).toHaveBeenCalledOnce();
	});

	it('reports success only once the worker is back', async () => {
		const { done } = resuming({ command_id: 'c2' });
		await vi.waitFor(() => expect(shown()).toContain('Resuming…'));
		expect(shown()).not.toContain('Session resumed');
		waiters.current!.resolveCommand('c2', { ok: true });
		await done;
		expect(shown()).toContain('Session resumed');
	});

	it('claims nothing about a server that reports nothing', async () => {
		await resuming(undefined).done;
		expect(shown()).toEqual(['Resume dispatched']);
	});
});
