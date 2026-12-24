<script lang="ts">
	import { Button, Text } from '@dorsk/tsumikit';
	import { heldFor, waiting, waitingId } from '#lib/waiting.svelte.ts';
	import { errMessage } from '#lib/api.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let { sessionId }: { sessionId: string } = $props();

	const held = $derived(heldFor(waiting.items, sessionId));
	const item = $derived(held[0]);
	let busy = $state(false);

	const choices = [
		{ id: 'followup', label: m.held_as_followup, title: m.held_as_followup_title },
		{ id: 'deliver', label: m.held_deliver, title: m.held_deliver_title },
		{ id: 'drop', label: m.waiting_drop, title: m.held_drop_title }
	];

	async function choose(action: string) {
		if (!item || busy) return;
		busy = true;
		try {
			await waiting.answer(waitingId(item), action);
		} catch (e) {
			toasts.error(errMessage(e));
		} finally {
			busy = false;
		}
	}
</script>

{#if item}
	<section class="held" data-testid="held-message" aria-label={m.waiting_kind_held_message()}>
		<Text size="xs" tone="warn" weight="medium">
			{held.length > 1 ? m.held_title_many({ count: held.length }) : m.waiting_kind_held_message()}
		</Text>
		<div class="words"><Text size="sm">{item.detail ?? item.title}</Text></div>
		<div class="choices">
			{#each choices as c (c.id)}
				<Button size="sm" variant="ghost" disabled={busy} title={c.title()} onclick={() => void choose(c.id)}>
					{c.label()}
				</Button>
			{/each}
		</div>
	</section>
{/if}

<style>
	.held {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		flex: none;
		padding: var(--sp-2) var(--sp-3);
		border-top: 1px solid var(--border);
	}
	.words {
		max-height: 6rem;
		overflow-y: auto;
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}
	.choices {
		display: flex;
		flex-wrap: wrap;
		gap: var(--sp-1);
		margin-inline-start: calc(-1 * var(--sp-2));
	}
</style>
