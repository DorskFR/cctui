<script lang="ts">
	import { untrack } from 'svelte';
	import type { SessionListItem } from '@bindings/SessionListItem';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { useQueryClient } from '@tanstack/svelte-query';
	import { EmptyState, Spinner } from '@dorsk/tsumikit';
	import SpawnModal from '#lib/components/organisms/SpawnModal.svelte';
	import { supportsAttachments } from '#lib/attachments.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { useSessions } from '#lib/queries/index.ts';
	import { qk } from '#lib/queries/keys.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { serverDrafts } from '#lib/serverDrafts.ts';
	import { recentSessions, shareableSessions } from '#lib/shareTargets.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import SessionPick from './SessionPick.svelte';
	import { putIntoDraft } from './deliver';
	import { NOTHING_STASHED, dropStash, promptOf, readShare, readStash, type Stashed } from './share.logic';

	const OFFERED = 12;

	const qc = useQueryClient();
	// A second share can arrive while the first is still open here.
	const share = $derived(readShare(page.url.searchParams));
	let stashed = $state.raw<Stashed | null>(null);
	let gone = $state(false);
	/** `opening`: a session was named in the share menu, and is looked for once. */
	let step = $state<'opening' | 'choosing' | 'giving' | 'new'>('opening');
	$effect(() => {
		const { stash } = share;
		stashed = stash ? null : NOTHING_STASHED;
		gone = false;
		step = 'opening';
		if (!stash) return;
		let live = true;
		void readStash(stash)
			.catch(() => null)
			.then((found) => {
				if (!live) return;
				stashed = found ?? NOTHING_STASHED;
				gone = !found;
			});
		return () => {
			live = false;
		};
	});
	const prompt = $derived(stashed ? promptOf(share, stashed) : '');
	const lost = $derived(share.lost || (gone && !prompt));

	const sessions = useSessions(() => false);
	// The list of the last visit may still hold a session archived since.
	const offered = $derived(
		sessions.isFetchedAfterMount ? shareableSessions(sessions.data?.sessions ?? [], recentSessions()) : []
	);
	const takesFiles = (s: SessionListItem) => hasFeature('uploads') && supportsAttachments(s.adapter_id);
	const takes = (s: SessionListItem) => !stashed?.files.length || takesFiles(s);

	const drop = async () => {
		if (share.stash) await dropStash(share.stash).catch(() => {});
	};
	const leave = (to: string) => void goto(to, { replaceState: true });

	async function give(session: SessionListItem) {
		if (step === 'giving' || !stashed) return;
		const { files } = stashed;
		step = 'giving';
		// The session's own draft arrives first, so that the share is added to it.
		await serverDrafts.ready;
		const problem = await putIntoDraft(session.id, prompt, files, takesFiles(session)).catch(() => m.share_not_kept());
		if (problem) {
			toasts.error(problem);
			step = 'choosing';
			return;
		}
		// Leaving can load the page anew, which would end the deletion.
		await drop();
		leave(`/sessions/${encodeURIComponent(session.id)}`);
	}

	$effect(() => {
		if (step !== 'opening' || !stashed || lost) return;
		const { target } = stashed;
		if (gone) toasts.error(m.share_files_gone());
		if (target && !sessions.isFetchedAfterMount && !sessions.isError) return;
		const session = target ? offered.find((s) => s.id === target) : undefined;
		untrack(() => {
			if (session && takes(session)) return void give(session);
			if (target && !session) toasts.info(m.share_session_gone());
			step = 'choosing';
		});
	});
</script>

{#if lost}
	<EmptyState
		icon="share"
		title={m.share_target_lost_title()}
		description={m.share_target_lost_body()}
		actionLabel={m.share_target_lost_action()}
		onAction={() => leave('/sessions')}
	/>
{:else if stashed && step === 'choosing'}
	<SessionPick
		{prompt}
		files={stashed.files}
		sessions={offered.slice(0, OFFERED)}
		{takes}
		onpick={(s) => void give(s)}
		onnew={() => (step = 'new')}
	/>
{:else if step === 'giving'}
	<div class="giving"><Spinner label={m.share_giving()} /></div>
{:else if stashed && step === 'new'}
	<SpawnModal
		prefill={prompt ? { prompt } : null}
		files={stashed.files}
		onclose={async () => {
			await drop();
			leave('/sessions');
		}}
		onspawned={async (id) => {
			await drop();
			void qc.invalidateQueries({ queryKey: qk.sessionsAll });
			leave(id ? `/sessions/${encodeURIComponent(id)}` : '/sessions');
		}}
	/>
{/if}

<style>
	.giving {
		display: grid;
		place-items: center;
		padding: var(--sp-10);
	}
</style>
