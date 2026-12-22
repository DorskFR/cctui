<script lang="ts">
	import type { ComponentProps } from 'svelte';
	import ConversationComposer from './ConversationComposer.svelte';
	import QuickReplyRow from './QuickReplyRow.svelte';
	import { QuickReplies, type QuickReplyInputs } from './quickReplies.svelte';

	let {
		inputs,
		composerProps
	}: {
		inputs: Omit<QuickReplyInputs, 'composer'>;
		composerProps: ComponentProps<typeof ConversationComposer>;
	} = $props();

	let composer = $state<ConversationComposer>();
	// svelte-ignore state_referenced_locally
	const quick = new QuickReplies({ ...inputs, composer: () => composer });
</script>

{#if quick.shown}
	<QuickReplyRow onreply={quick.reply} />
{/if}
<ConversationComposer bind:this={composer} {...composerProps} />
