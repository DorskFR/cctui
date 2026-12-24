<script lang="ts">
	// The line above a spawn prompt: recent prompts, the field's label, the tools.
	import type { Snippet } from 'svelte';
	import PromptHistoryMenu from '#lib/components/molecules/PromptHistoryMenu.svelte';

	let {
		id,
		label,
		onpick,
		tools,
		wide
	}: {
		/** Of the prompt field. */
		id: string;
		label: string;
		onpick: (prompt: string) => void;
		tools?: Snippet;
		wide: boolean;
	} = $props();
</script>

<div class="prompt-head">
	<PromptHistoryMenu {onpick} />
	<label class="prompt-label" for={id}>{label}</label>
	{#if tools}<span class="prompt-tools" class:wide>{@render tools()}</span>{/if}
</div>

<style>
	.prompt-head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sp-1) var(--sp-2);
		min-height: var(--box-sm);
	}
	.prompt-label {
		white-space: nowrap;
		font-size: var(--fs-sm);
		font-weight: var(--fw-semibold);
		color: var(--text-muted);
	}
	.prompt-tools {
		display: inline-flex;
		align-items: center;
		margin-inline-start: auto;
	}
	.prompt-tools.wide {
		flex-basis: 100%;
		margin-inline-start: 0;
	}
</style>
