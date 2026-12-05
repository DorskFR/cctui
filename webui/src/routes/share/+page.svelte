<script lang="ts">
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { useQueryClient } from '@tanstack/svelte-query';
	import { EmptyState } from '@dorsk/tsumikit';
	import SpawnModal from '#lib/components/organisms/SpawnModal.svelte';
	import { qk } from '#lib/queries/keys.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { readShare, takeSharedFiles } from './share.logic';

	const qc = useQueryClient();
	const share = readShare(page.url.searchParams);
	let files = $state<File[] | null>(share.stash ? null : []);

	onMount(() => {
		if (share.stash) void takeSharedFiles(share.stash).then((f) => (files = f), () => (files = []));
	});

	const leave = (to: string) => void goto(to, { replaceState: true });
</script>

{#if share.lost}
	<EmptyState
		icon="share"
		title={m.share_target_lost_title()}
		description={m.share_target_lost_body()}
		actionLabel={m.share_target_lost_action()}
		onAction={() => leave('/sessions')}
	/>
{:else if files}
	<SpawnModal
		prefill={share.prompt ? { prompt: share.prompt } : null}
		{files}
		onclose={() => leave('/sessions')}
		onspawned={(id) => {
			void qc.invalidateQueries({ queryKey: qk.sessionsAll });
			leave(id ? `/sessions/${encodeURIComponent(id)}` : '/sessions');
		}}
	/>
{/if}
