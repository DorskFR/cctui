import { describe, expect, it, vi } from 'vitest';
import { ApiError } from '#lib/api.ts';
import { runOrConfirm } from './presetRun';

const preset = { id: 'p-1', machine_id: 'm-1' };
const queued = { event_id: 'e', lane_id: 'l' };

describe('running a preset on another user\'s personal login', () => {
	it('a 428 on Run now asks, and the confirmed run names the preset machine', async () => {
		const run = vi.fn(() => Promise.reject(new ApiError(428, 'terms')));
		const ask = vi.fn(async () => true);
		const confirmed = vi.fn(async () => queued);
		expect(await runOrConfirm(preset, run, ask, confirmed)).toBe(queued);
		expect(run).toHaveBeenCalledWith('p-1');
		expect(ask).toHaveBeenCalledTimes(1);
		expect(confirmed).toHaveBeenCalledWith('p-1', 'm-1');
	});

	it('cancelling queues nothing', async () => {
		const confirmed = vi.fn(async () => queued);
		const run = () => Promise.reject(new ApiError(428, 'terms'));
		expect(await runOrConfirm(preset, run, async () => false, confirmed)).toBeNull();
		expect(confirmed).not.toHaveBeenCalled();
	});

	it('a run that needs no confirmation never asks', async () => {
		const ask = vi.fn(async () => true);
		expect(await runOrConfirm(preset, async () => queued, ask)).toBe(queued);
		expect(ask).not.toHaveBeenCalled();
	});
});
