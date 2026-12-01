import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from '#lib/api.ts';
import type { SpawnRequest } from '@bindings/SpawnRequest';
import { SHARING_CONFIRM_HEADER, needsSharingConfirm, spawnConfirmed, spawnOrConfirm } from './sharingConfirm';

const body = { machine_id: 'm-1', working_dir: '/w', adapter_id: 'antigravity' } as SpawnRequest;

afterEach(() => vi.unstubAllGlobals());

describe('sharing confirmation', () => {
	it('only a 428 asks the spawner to confirm', () => {
		expect(needsSharingConfirm(new ApiError(428, 'terms'))).toBe(true);
		expect(needsSharingConfirm(new ApiError(409, 'busy'))).toBe(false);
		expect(needsSharingConfirm(new Error('x'))).toBe(false);
	});

	it('resends the spawn naming the target machine in the header', async () => {
		const fetch = vi.fn(
			async () => new Response(JSON.stringify({ command_id: 'c', status: 'dispatched' }), { status: 202 })
		);
		vi.stubGlobal('fetch', fetch);
		const res = await spawnConfirmed(body);
		expect(res.command_id).toBe('c');
		const init = (fetch.mock.calls[0] as unknown as [string, RequestInit])[1];
		expect(new Headers(init.headers).get(SHARING_CONFIRM_HEADER)).toBe('m-1');
		expect(init.method).toBe('POST');
		expect(JSON.parse((init.body as FormData).get('request') as string).adapter_id).toBe('antigravity');
	});

	it('surfaces a refused confirmation as an ApiError', async () => {
		vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ error: 'nope' }), { status: 400 })));
		await expect(spawnConfirmed(body)).rejects.toMatchObject({ status: 400, message: 'nope' });
	});
});

describe('spawnOrConfirm', () => {
	const refused = () => Promise.reject(new ApiError(428, 'terms'));
	const ok = { command_id: 'c', status: 'dispatched' } as never;

	it('cancelling the warning spawns nothing', async () => {
		const confirmed = vi.fn(async () => ok);
		const spawn = vi.fn(refused);
		const res = await spawnOrConfirm({ actions: { spawn }, uploadFiles: [], askSharing: async () => false }, body, confirmed);
		expect(res).toBeNull();
		expect(spawn).toHaveBeenCalledTimes(1);
		expect(confirmed).not.toHaveBeenCalled();
	});

	it('confirming resends the spawn with the confirmation', async () => {
		const confirmed = vi.fn(async () => ok);
		const res = await spawnOrConfirm({ actions: { spawn: refused }, uploadFiles: [], askSharing: async () => true }, body, confirmed);
		expect(res).toBe(ok);
		expect(confirmed).toHaveBeenCalledWith(body, []);
	});

	it('any other failure is not a question', async () => {
		const askSharing = vi.fn(async () => true);
		const spawn = () => Promise.reject(new ApiError(503, 'offline'));
		await expect(spawnOrConfirm({ actions: { spawn }, uploadFiles: [], askSharing }, body)).rejects.toMatchObject({ status: 503 });
		expect(askSharing).not.toHaveBeenCalled();
	});
});
