<script lang="ts">
	import { Button } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let { onreply }: { onreply: (text: string) => void } = $props();

	const replies = $derived([m.quick_reply_yes(), m.quick_reply_no()]);
</script>

<div class="quick-replies" role="group" aria-label={m.quick_reply_group()} data-testid="quick-replies">
	{#each replies as text (text)}
		<span class="slot"><Button block onclick={() => onreply(text)}>{text}</Button></span>
	{/each}
</div>

<style>
	.quick-replies {
		display: flex;
		gap: var(--sp-2);
	}
	.slot {
		display: grid;
		min-width: 72px;
	}
</style>
