import { formatTimestamp } from '@dorsk/tsumikit';
import { ApiError, errMessage } from '#lib/api.ts';
import type { SpawnRequest } from '@bindings/SpawnRequest';
import { ws, type SpawnProbeHit } from '#lib/ws.svelte.ts';
import { toasts } from '#lib/toast.svelte.ts';
import {
	drafts,
	LAST_MACHINE,
	LAST_SPAWN_NAME,
	LAST_SPAWN_LABELS,
	FOLLOWUP_ARCHIVE_SOURCE,
	normalizeDir
} from '#lib/drafts.ts';
import { machineMemoryKey, dispatchMemoryKey, entryFromForm } from '#lib/spawnMemory.ts';
import { settings } from '#lib/settings.svelte.ts';
import { m } from '#lib/paraglide/messages.js';
import { buildDispatchBody } from './dispatchBody';
import { attachLabelsTo } from './labelAttach';
import { findSpawnedSession } from './spawnMatch';
import { envMap } from './spawnBody';
import { keepsStoredValue } from './envRows';
import type { SpawnForm } from './spawnForm.svelte';
import { findInvite, JOIN_PROMPT, stripInvite } from '#lib/cctuiverse.ts';
import { joinAfterSpawn } from '#lib/cctuiverseJoin.ts';
import { cctuiverseConfig } from '#lib/cctuiverseConfig.svelte.ts';
import { pendingSpawns } from '#lib/pendingSpawns.svelte.ts';
import { hasFeature } from '#lib/features.svelte.ts';
import { endpoints } from '#lib/queries/index.ts';
import type { RepeatDraftRequest } from '@bindings/RepeatDraftRequest';
import { launchDraftConfirmed, sendOrConfirm, spawnOrConfirm } from './sharingConfirm';

/** Identity of the form's file set: what decides whether a save has to ship
 *  the bytes again. */
export function fileSetKey(files: File[]): string {
	return files.map((f) => `${f.name}\u0000${f.size}\u0000${f.lastModified}`).join('\n');
}

/** Write the form to its draft row (created on first save, updated in place
 *  after) and returns the draft id. With `withFiles` the files go up too,
 *  re-sent only when the set changed since the last upload; autosave leaves
 *  them in the browser until the user saves, schedules or launches. */
async function persistDraft(sf: SpawnForm, withFiles: boolean): Promise<string> {
	const stored = withFiles ? sf.loadDraftFiles() : null;
	if (stored) await stored;
	const body = sf.draftBody();
	const files = withFiles ? [...sf.uploadFiles] : [];
	const key = fileSetKey(files);
	if (sf.draftId) {
		try {
			await sf.actions.updateDraft(sf.draftId, body);
			if (withFiles && key !== sf.syncedFileSet) {
				await sf.actions.setDraftAttachments(sf.draftId, files);
				sf.syncedFileSet = key;
			}
			return sf.draftId;
		} catch (e) {
			if (!(e instanceof ApiError && e.status === 404)) throw e;
			sf.draftId = null;
		}
	}
	const res = await sf.actions.spawn({ ...body, save_draft: true }, files);
	sf.draftFilesLoaded = true;
	sf.draftId = String(res.command_id);
	if (withFiles) sf.syncedFileSet = key;
	return sf.draftId;
}

/** Server autosave: the form mirrored to its draft row. False when it can't
 * be a draft yet. */
export async function autosave(sf: SpawnForm): Promise<boolean> {
	sf.cancelAutosave();
	if (sf.busy || sf.autosaving || !sf.autosaveReady) return false;
	sf.autosaving = true;
	try {
		await persistDraft(sf, false);
		return true;
	} catch (e) {
		toasts.error(m.spawn_toast_save_draft_failed({ error: errMessage(e) }));
		return false;
	} finally {
		sf.autosaving = false;
	}
}

export async function saveDraft(sf: SpawnForm) {
	sf.cancelAutosave();
	await persistDraft(sf, true);
	drafts.set(LAST_MACHINE, sf.form.machine_id);
	drafts.set(LAST_SPAWN_NAME, sf.form.name.trim());
	toasts.ok(m.spawn_toast_saved_draft());
	sf.finish();
}

/** Save the form as a draft and queue it to launch at `at`. The draft is the
 *  unit of scheduling: the server relaunches it through the normal spawn path,
 *  and a failed launch leaves it in place. */
export async function scheduleLaunch(sf: SpawnForm, at: Date) {
	sf.cancelAutosave();
	const draftId = await persistDraft(sf, true);
	await sf.actions.scheduleDraftLaunch(draftId, at.toISOString());
	drafts.set(LAST_MACHINE, sf.form.machine_id);
	drafts.set(LAST_SPAWN_NAME, sf.form.name.trim());
	toasts.ok(
		m.spawn_toast_scheduled({
			when: formatTimestamp(at, 'datetime')
		})
	);
	// The draft row now owns the payload; dropping the local slot keeps a later
	// form for the same cwd from restoring a schedule the user already placed.
	sf.draftId = null;
	sf.finish();
}

/** Save the form as a draft and turn it into a repeating schedule: the
 *  server moves the payload, sealed env and files to the schedule and drops
 *  the draft, so nothing secret passes through the browser. */
export async function scheduleRepeat(sf: SpawnForm, body: RepeatDraftRequest) {
	sf.cancelAutosave();
	const draftId = await persistDraft(sf, true);
	const preset = await endpoints.scheduleDraftRepeat(draftId, body);
	toasts.ok(m.spawn_toast_repeat_scheduled({ name: preset.name }));
	sf.draftId = null;
	sf.finish();
}

async function spawnProbe(sf: SpawnForm, sessionId: string): Promise<SpawnProbeHit | null> {
	const { sessions } = await sf.labelApi.listSessions();
	return sessions.find((s) => s.id === sessionId) ?? null;
}

/** Stored env values never come back to the browser: a form relying on one
 *  launches through its draft, whose launch opens the sealed env server-side. */
async function launch(sf: SpawnForm, body: SpawnRequest, rewritten: boolean) {
	if (!sf.draftId || rewritten || !keepsStoredValue(sf.envRows)) {
		return spawnOrConfirm(sf, body);
	}
	const draftId = await persistDraft(sf, true);
	const env = envMap(sf.envRows);
	const res = await sendOrConfirm(
		() => sf.actions.launchDraft(draftId, env),
		() => launchDraftConfirmed(draftId, body.machine_id, env),
		() => sf.askSharing()
	);
	if (res) sf.draftId = null;
	return res;
}

export async function spawnOnMachine(sf: SpawnForm) {
	sf.cancelAutosave();
	sf.spawnFailure = null;
	const stored = sf.loadDraftFiles();
	if (stored) await stored;
	const body: SpawnRequest = sf.buildSpawnBody();
	if (sf.dictated && body.prompt) body.dictated = true;
	const invite = hasFeature('federation') ? findInvite(sf.form.prompt) : null;
	const joinLabel = (sf.joinLabel.trim() || sf.form.name.trim()).slice(0, 80);
	if (invite) {
		if (!cctuiverseConfig.enabled) {
			toasts.error(m.cctuiverse_disabled_invite());
			return;
		}
		if (!joinLabel) {
			toasts.error(m.cctuiverse_label_required());
			return;
		}
		body.prompt = stripInvite(sf.form.prompt.trim(), invite, JOIN_PROMPT);
	}
	const labelIds = [...sf.labelIds];
	const memoryCwd = normalizeDir(sf.form.working_dir.trim());
	const memoryMachine = sf.form.machine_id;
	const profile = sf.selectedProfile;
	const res = await launch(sf, body, !!invite);
	if (!res) {
		toasts.info(m.spawn_sharing_cancelled());
		return;
	}
	if (res.account) toasts.info(m.spawn_toast_bound_account({ account: res.account }));
	drafts.set(LAST_MACHINE, sf.form.machine_id);
	drafts.set(LAST_SPAWN_NAME, sf.form.name.trim());
	if (sf.canLabel) drafts.set(LAST_SPAWN_LABELS, labelIds.join(','));
	// Saved on submit (not on confirmed success) so a slow spawn still
	// records the operator's intent.
	settings.rememberSpawn(machineMemoryKey(memoryMachine, memoryCwd), {
		...entryFromForm(sf.effectiveForm),
		// A launch without a profile leaves the machine's last-used one in place.
		profile_id: profile?.id ?? settings.lastEntryFor(memoryMachine)?.profile_id
	});
	if (res.status === 'queued') {
		toasts.ok(m.spawn_toast_queued());
		sf.discardMirror();
		sf.onclose();
		return;
	}
	toasts.info(m.spawn_toast_spawning());
	let sessionId = res.session_id ?? null;
	const result = await ws.awaitSpawn(res.command_id, sessionId, {
		// Codex/OpenCode choose their id after dispatch. Their persisted spawn_key
		// lets the list recover even an ack lost before this waiter was installed.
		probe: async () => {
			const { sessions } = await sf.labelApi.listSessions();
			const hit = findSpawnedSession(sessions, memoryMachine, res.command_id, sessionId);
			if (hit) sessionId = hit.id;
			return hit;
		}
	});
	if (invite && sessionId && (result.ok || result.timedOut)) {
		const confirmedId = sessionId;
		void joinAfterSpawn(invite, confirmedId, joinLabel, { probe: () => spawnProbe(sf, confirmedId) }).then(
			(link) => toasts.ok(m.cctuiverse_linked_with({ peer: link.peer_label ?? '' })),
			(e) => toasts.error(m.cctuiverse_join_failed({ error: errMessage(e) }), 0)
		);
	}
	if (sf.followupParent) drafts.set(FOLLOWUP_ARCHIVE_SOURCE, sf.archiveSource ? '1' : '0');
	if (result.ok) {
		toasts.ok(m.spawn_toast_spawned());
		sf.discardMirror();
		sf.finish(sessionId);
	} else if (result.timedOut) {
		// No confirmation ≠ failed: cold spawns routinely land after the wait.
		// Keep the draft so a real miss is one re-open away; re-submitting
		// blindly would dispatch a second agent. The list shows a pending card
		// that the late verdict settles.
		pendingSpawns.add({
			commandId: res.command_id,
			sessionId,
			machineId: memoryMachine,
			name: sf.form.name.trim(),
			workingDir: memoryCwd
		});
		sf.onspawned(sessionId);
		sf.onclose();
	} else {
		sf.spawnFailure = result.error ?? m.spawn_error_unknown();
		toasts.error(m.spawn_toast_spawn_failed({ error: sf.spawnFailure }));
	}
}

export async function dispatchToK8s(sf: SpawnForm) {
	// Stable across retries so the server's idempotency dedup makes a
	// re-submit a genuine retry, not a second pod. Cleared on success.
	if (hasFeature('federation') && findInvite(sf.form.prompt)) {
		toasts.error(m.cctuiverse_dispatch_unsupported());
		return;
	}
	sf.pendingDispatchId ??= crypto.randomUUID();
	const body = buildDispatchBody(sf.form, envMap(sf.envRows), sf.dispatchProvider, sf.pendingDispatchId);
	const labelIds = [...sf.labelIds];
	if (labelIds.length) body.label_ids = labelIds;
	const dispatchedId = sf.pendingDispatchId;
	const res = await sf.actions.dispatch(body);
	drafts.set(LAST_SPAWN_NAME, sf.form.name.trim());
	settings.rememberSpawn(dispatchMemoryKey(sf.form.dispatcher, sf.form.repo), entryFromForm(sf.form));
	if (sf.canLabel) drafts.set(LAST_SPAWN_LABELS, labelIds.join(','));
	void attachLabelsTo(sf.labelApi, dispatchedId, labelIds).then((missed) => {
		if (missed.length) toasts.error(m.spawn_toast_labels_missed({ count: missed.length }));
	});
	toasts.ok(m.spawn_toast_dispatched({ dispatcher: res.dispatcher, handle: res.handle }));
	sf.pendingDispatchId = null;
	sf.discardMirror();
	sf.finish(dispatchedId);
}
