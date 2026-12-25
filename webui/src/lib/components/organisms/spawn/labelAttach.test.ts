import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { attachLabelsTo } from './labelAttach';

const attachLabel = vi.fn();
const session = vi.fn();
const api = { attachLabel, session };

beforeEach(() => {
	vi.useFakeTimers();
	attachLabel.mockReset().mockResolvedValue(undefined);
	session.mockReset().mockResolvedValue({});
});
afterEach(() => vi.useRealTimers());

describe('labels of a dispatched session', () => {
	it('wait until the worker has registered it', async () => {
		session.mockRejectedValueOnce(new Error('404')).mockRejectedValueOnce(new Error('404'));
		const done = attachLabelsTo(api, 's-1', ['l1', 'l2']);
		await vi.advanceTimersByTimeAsync(1_000);
		expect(attachLabel).not.toHaveBeenCalled();
		await vi.advanceTimersByTimeAsync(60_000);
		expect(await done).toEqual([]);
		expect(attachLabel.mock.calls).toEqual([
			['s-1', 'l1'],
			['s-1', 'l2']
		]);
	});

	it('names those that never got there', async () => {
		attachLabel.mockRejectedValueOnce(new Error('gone'));
		expect(await attachLabelsTo(api, 's-1', ['l1', 'l2'])).toEqual(['l1']);

		session.mockRejectedValue(new Error('404'));
		attachLabel.mockClear();
		const done = attachLabelsTo(api, 's-2', ['l1']);
		await vi.advanceTimersByTimeAsync(60 * 60_000);
		expect(await done).toEqual(['l1']);
		expect(attachLabel).not.toHaveBeenCalled();
	});

	it('asks nothing without labels', async () => {
		expect(await attachLabelsTo(api, 's-1', [])).toEqual([]);
		expect(session).not.toHaveBeenCalled();
	});
});
