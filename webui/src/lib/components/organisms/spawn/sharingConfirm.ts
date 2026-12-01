// A spawn the server refuses with 428 runs a harness on another user's
// personal login; it goes through only once the spawner confirms, by naming
// the target machine in the confirmation header.
import { ApiError, apiFetch } from '#lib/api.ts';
import { apiBase } from '#lib/config.ts';
import type { SpawnRequest } from '@bindings/SpawnRequest';
import type { SpawnResponse } from '@bindings/SpawnResponse';

export const SHARING_CONFIRM_HEADER = 'x-cctui-confirm-sharing';

export const needsSharingConfirm = (e: unknown): boolean =>
	e instanceof ApiError && e.status === 428;

async function errorOf(res: Response): Promise<ApiError> {
	let msg = `${res.status} ${res.statusText}`;
	try {
		const err = (await res.json())?.error;
		if (typeof err === 'string' && err) msg = err;
	} catch {
		/* non-JSON error body */
	}
	return new ApiError(res.status, msg);
}

/** The spawn resent with the spawner's confirmation for `body.machine_id`. */
export async function spawnConfirmed(body: SpawnRequest, files: File[] = []): Promise<SpawnResponse> {
	const form = new FormData();
	form.append('request', JSON.stringify(body));
	for (const f of files) form.append('files', f, f.name);
	const url = new URL(`${apiBase()}/sessions/spawn`, globalThis.location?.href).toString();
	const res = await apiFetch(url, {
		method: 'POST',
		headers: { [SHARING_CONFIRM_HEADER]: body.machine_id },
		body: form
	});
	if (!res.ok) throw await errorOf(res);
	return (await res.json()) as SpawnResponse;
}

export interface SharingSpawner {
	actions: { spawn: (body: SpawnRequest, files: File[]) => Promise<SpawnResponse> };
	uploadFiles: File[];
	askSharing: () => Promise<boolean>;
}

/** The spawn, sent again with the confirmation only once the spawner
 *  confirms; `null` when they cancel, and nothing was spawned. */
export async function spawnOrConfirm(
	sf: SharingSpawner,
	body: SpawnRequest,
	confirmed: typeof spawnConfirmed = spawnConfirmed
): Promise<SpawnResponse | null> {
	try {
		return await sf.actions.spawn(body, sf.uploadFiles);
	} catch (e) {
		if (!needsSharingConfirm(e)) throw e;
		if (!(await sf.askSharing())) return null;
		return confirmed(body, sf.uploadFiles);
	}
}
