import { untrack } from 'svelte';
import { useQueryClient } from '@tanstack/svelte-query';
import type { MachineResourcesRow } from '@bindings/MachineResourcesRow';
import type { SessionListResponse } from '@bindings/SessionListResponse';
import { ws } from '#lib/ws.svelte.ts';
import { composerKey } from '#lib/drafts.ts';
import { serverDrafts } from '#lib/serverDrafts.ts';
import { useSessions, useVersion, qk, usageKeys, type AccountUsageEntry } from '#lib/queries/index.ts';
import { patchUsageEntries } from '#lib/stats/accounts.ts';
import { patchRow } from '#lib/stats/machines.ts';
import { setUploadCaps } from '#lib/uploadCaps.svelte.ts';
import { fontScale } from '#lib/fontscale.svelte.ts';
import { notify } from '#lib/notify.svelte.ts';
import { notifications } from '#lib/notifications.svelte.ts';
import { connectWaiting, waiting } from '#lib/waiting.svelte.ts';
import { settings } from '#lib/settings.svelte.ts';
import { followLiveSession } from '#lib/voice/liveSessionWatch.svelte.ts';

/** Must be called during component init, inside the query provider. */
export function installShellWatchers() {
	const version = useVersion();
	const qc = useQueryClient();
	const sessions = useSessions(() => false);

	$effect(() => notify.setInstanceName(version.data?.instance_name ?? null));
	$effect(() => setUploadCaps(version.data?.upload_caps));

	$effect(() => {
		void ws.changeTick;
		qc.invalidateQueries({ queryKey: qk.sessionsAll });
	});

	// Patched in place on both list caches; the 60s poll reconciles the rest.
	$effect(() =>
		ws.onListPatch((p) => {
			const { session_id, ...fields } = p;
			for (const key of [qk.sessions(false), qk.sessions(true), qk.sessions(false, true)]) {
				qc.setQueryData<SessionListResponse>(key, (old) =>
					old
						? {
								...old,
								sessions: old.sessions.map((s) => (s.id === session_id ? { ...s, ...fields } : s))
							}
						: old
				);
			}
		})
	);

	// Patched in place: invalidating would refetch and undo what the push saved.
	$effect(() =>
		ws.onAccountUsage((ev) => {
			qc.setQueryData<AccountUsageEntry[]>(usageKeys.all(), (old) =>
				patchUsageEntries(old, ev.account_id, ev.usage)
			);
			qc.setQueryData(usageKeys.one(ev.account_id), ev.usage);
		})
	);
	$effect(() =>
		ws.onMachineResources((ev) => {
			qc.setQueryData<MachineResourcesRow[]>(qk.machineResources, (old) =>
				patchRow(old, ev.machine_id, ev.resources, new Date().toISOString())
			);
		})
	);

	const needsInput = $derived(
		(sessions.data?.sessions ?? []).filter((s) => s.attention === 'needs_input')
	);
	const covered = $derived(
		new Set(notifications.items.flatMap((n) => (n.session_id ? [n.session_id] : [])))
	);

	$effect(() => notifications.connect(ws));
	$effect(() => connectWaiting(ws));
	$effect(() => ws.onNotification((n) => notify.announce(n)));
	// Its words are in the message field on the server; the call may be over.
	$effect(() =>
		ws.onNotification((n) => {
			if (n.session_id && n.collapse_key?.startsWith('voice_undelivered:')) {
				void serverDrafts.refresh(composerKey(n.session_id));
			}
		})
	);
	$effect(() => notify.setUnread(notifications.unread));
	// A socket that was down missed frames: every (re)open reloads the list.
	$effect(() => {
		if (ws.status !== 'open') return;
		untrack(() => {
			void notifications.load().catch(() => {});
			void waiting.load().catch(() => {});
		});
	});
	$effect(() => notify.reconcile(needsInput, covered));
	$effect(() => notify.reconcileCompleted(sessions.data?.sessions));
	followLiveSession(() => sessions.data?.sessions);

	$effect(() => {
		const f = fontScale.current;
		if (settings.state.display.fontScale !== f) settings.setDisplay({ fontScale: f });
	});
}
