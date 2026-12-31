// A spawn the server refuses with 428 runs a harness on another user's
// personal login; it goes through only once the spawner confirms, by naming
// the target machine in the confirmation header.
import { ApiError, apiFetch } from '#lib/api.ts';
import { apiBase } from '#lib/config.ts';
import { withFiles } from '#lib/uploads.svelte.ts';
import type { SpawnRequest } from '@bindings/SpawnRequest';
import type { PresetRun } from '@bindings/PresetRun';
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
	const send = async (form: FormData) => {
		const res = await apiFetch(`${apiBase()}/sessions/spawn`, {
			method: 'POST',
			headers: { [SHARING_CONFIRM_HEADER]: body.machine_id },
			body: form
		});
		if (!res.ok) throw await errorOf(res);
		return (await res.json()) as SpawnResponse;
	};
	return withFiles(files, send, () => {
		const form = new FormData();
		form.append('request', JSON.stringify(body));
		return form;
	});
}

async function postConfirmed<T>(path: string, machine: string, body: unknown): Promise<T> {
	const res = await apiFetch(`${apiBase()}${path}`, {
		method: 'POST',
		headers: { 'content-type': 'application/json', [SHARING_CONFIRM_HEADER]: machine },
		body: JSON.stringify(body)
	});
	if (!res.ok) throw await errorOf(res);
	return (await res.json()) as T;
}

/** The draft launch resent with the spawner's confirmation for `machine`. */
export const launchDraftConfirmed = (id: string, machine: string, env: Record<string, string> = {}) =>
	postConfirmed<SpawnResponse>(`/sessions/${id}/launch`, machine, { env });

/** The preset run resent with the runner's confirmation for `machine`. */
export const runPresetConfirmed = (id: string, machine: string) =>
	postConfirmed<PresetRun>(`/presets/${id}/run`, machine, {});

/** `send`, then `resend` with the confirmation only once the user confirms;
 *  `null` when they cancel, and nothing was resent. */
export async function sendOrConfirm<T>(
	send: () => Promise<T>,
	resend: () => Promise<T>,
	ask: () => Promise<boolean>
): Promise<T | null> {
	try {
		return await send();
	} catch (e) {
		if (!needsSharingConfirm(e)) throw e;
		if (!(await ask())) return null;
		return resend();
	}
}

export interface SharingSpawner {
	actions: { spawn: (body: SpawnRequest, files: File[]) => Promise<SpawnResponse> };
	uploadFiles: File[];
	askSharing: () => Promise<boolean>;
}

/** The spawn, sent again with the confirmation only once the spawner
 *  confirms; `null` when they cancel, and nothing was spawned. */
export function spawnOrConfirm(
	sf: SharingSpawner,
	body: SpawnRequest,
	confirmed: typeof spawnConfirmed = spawnConfirmed
): Promise<SpawnResponse | null> {
	return sendOrConfirm(
		() => sf.actions.spawn(body, sf.uploadFiles),
		() => confirmed(body, sf.uploadFiles),
		() => sf.askSharing()
	);
}
