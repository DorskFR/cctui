<script lang="ts">
	import PendingSpawnRow from '#lib/components/molecules/PendingSpawnRow.svelte';
	import { pendingSpawns } from '#lib/pendingSpawns.svelte.ts';
	import RowFrame from './RowFrame.svelte';
	import type { SessionsPage } from './sessionsPage.svelte';

	let { sp }: { sp: Pick<SessionsPage, 'items'> } = $props();

	const knownIds = $derived(sp.items.map((s) => s.id));
	const rows = $derived(pendingSpawns.starting(knownIds));
	$effect(() => {
		pendingSpawns.adopt(sp.items);
		pendingSpawns.settle(knownIds);
	});
</script>

{#if rows.length > 0}
	<div data-journey="section" data-journey-key="pending">
		<RowFrame>
			{#each rows as p (p.commandId)}
				<PendingSpawnRow spawn={p} ondismiss={(id) => pendingSpawns.dismiss(id)} />
			{/each}
		</RowFrame>
	</div>
{/if}
