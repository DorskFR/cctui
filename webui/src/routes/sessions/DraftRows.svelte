<script lang="ts">
	import type { SessionListItem } from '@bindings/SessionListItem';
	import SessionCard from '#lib/components/organisms/SessionCard.svelte';
	import { useAccounts } from '#lib/queries/index.ts';
	import RowFrame from './RowFrame.svelte';
	import { draftPreview, draftRowSession } from './sessions.logic';
	import type { SessionsPage } from './sessionsPage.svelte';

	let { sp, rows }: { sp: SessionsPage; rows: SessionListItem[] } = $props();

	const accounts = useAccounts();
	const shaped = $derived(rows.map((s) => draftRowSession(s, accounts.data ?? [])));
</script>

{#if sp.cardView}
	<div class="card-grid">{@render draftItems(shaped, true)}</div>
{:else if shaped.length > 0}
	<RowFrame>{@render draftItems(shaped, false)}</RowFrame>
{/if}

{#snippet draftItems(rows: SessionListItem[], grid: boolean)}
	{#each rows as s, i (s.id)}
		<div class="parent-row">
			<SessionCard
				session={s}
				variant={grid ? 'card' : 'row'}
				listTop={!grid && i === 0}
				listBottom={!grid && i === rows.length - 1}
				showMachine={sp.showMachine}
				accentHue={sp.accentOf(s)}
				draft
				draftLaunching={sp.launchingDraft === s.id}
				preview={draftPreview(s)}
				onLaunch={sp.launchDraft}
				onEdit={sp.editDraft}
				onDiscard={sp.discardDraft}
				onCancelSchedule={sp.cancelDraftSchedule}
				onopen={() => {}}
			/>
		</div>
	{/each}
{/snippet}

<style>
	.parent-row {
		position: relative;
	}
	.card-grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(min(100%, 20rem), 26.75rem));
		justify-content: start;
		align-items: stretch;
		gap: var(--sp-3);
	}
	@container (max-width: 40rem) {
		.card-grid {
			grid-template-columns: minmax(0, 1fr);
		}
	}
</style>
