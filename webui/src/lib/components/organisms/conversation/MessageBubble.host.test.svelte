<script lang="ts">
	import MessageBubble from './MessageBubble.svelte';
	import { setBubbleExpansions, type BubbleExpansions } from './scroll.svelte';

	let {
		expansions,
		seq,
		html,
		unclamped = false
	}: { expansions: BubbleExpansions; seq: number; html: string; unclamped?: boolean } = $props();
	// svelte-ignore state_referenced_locally
	setBubbleExpansions(expansions);
</script>

<div class="line" data-seq={seq}>
	<MessageBubble role="assistant" {html} {unclamped} />
</div>
