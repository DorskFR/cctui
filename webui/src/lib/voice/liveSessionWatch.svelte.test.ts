import { afterEach, describe, expect, it, vi } from 'vitest';
import { liveSession } from './liveSession.svelte.ts';
import { FOLLOW_UP_WAIT_MS, movesOn } from './liveSessionWatch.svelte.ts';

describe('live voice whose session was archived', () => {
	afterEach(() => {
		vi.useRealTimers();
		liveSession.voice.status = 'off';
		liveSession.sessionId = null;
	});
	const talking = (status: 'listening' | 'reconnecting') => {
		vi.useFakeTimers();
		liveSession.sessionId = 'a';
		liveSession.voice.status = status;
		const end = vi.fn();
		void movesOn('a').then(end);
		return end;
	};

	it('moves on with the follow-up the server names', async () => {
		const end = talking('listening');
		await vi.advanceTimersByTimeAsync(2000);
		expect(end).not.toHaveBeenCalled();
		liveSession.sessionId = 'a2';
		await vi.advanceTimersByTimeAsync(1000);
		expect(end).toHaveBeenCalledWith(true);
	});

	it('ends when nobody takes its place', async () => {
		const end = talking('listening');
		await vi.advanceTimersByTimeAsync(FOLLOW_UP_WAIT_MS + 1000);
		expect(end).toHaveBeenCalledWith(false);
	});

	it('waits for the connection before it judges', async () => {
		const end = talking('reconnecting');
		await vi.advanceTimersByTimeAsync(60_000);
		expect(end).not.toHaveBeenCalled();
		liveSession.voice.status = 'listening';
		liveSession.sessionId = 'a2';
		await vi.advanceTimersByTimeAsync(1000);
		expect(end).toHaveBeenCalledWith(true);
	});
});
