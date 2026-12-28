import { afterEach, beforeEach, expect, it, vi } from 'vitest';

beforeEach(() => {
	vi.useFakeTimers({ now: 1_000_000 });
	vi.resetModules();
});
afterEach(() => void vi.useRealTimers());

it('sends a short silence, once in two minutes, and again after a failure', async () => {
	const { wakeSpeech } = await import('./wakeSpeech');
	const send = vi.fn(async (_clip: Blob) => {});
	wakeSpeech(send);
	wakeSpeech(send);
	expect(send).toHaveBeenCalledTimes(1);
	expect(send.mock.calls[0][0]).toMatchObject({ type: 'audio/wav', size: 44 + 8_000 });
	vi.advanceTimersByTime(2 * 60_000);
	send.mockRejectedValueOnce(new Error('away'));
	wakeSpeech(send);
	await vi.advanceTimersByTimeAsync(0);
	wakeSpeech(send);
	expect(send).toHaveBeenCalledTimes(3);
});
