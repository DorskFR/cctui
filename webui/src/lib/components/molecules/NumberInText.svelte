<script lang="ts">
	import { Input, Text } from '@dorsk/tsumikit';
	import { SLOT } from '#lib/components/atoms/InlineCode.svelte';

	// A number field inside its own sentence: the message says where it stands.
	let {
		id,
		text,
		value = $bindable(),
		width = '4rem',
		...rest
	}: {
		id: string;
		/** The message, with `SLOT` in place of the field. */
		text: string;
		value: number | null;
		width?: string;
		min?: string;
		max?: string;
		step?: string;
		placeholder?: string;
		disabled?: boolean;
		invalid?: boolean;
	} = $props();

	const parts = $derived(text.split(SLOT).map((part) => part.trim()));
</script>

<label for={id}>
	{#each parts as part, i (i)}
		{#if part}<Text as="span" size="xs" tone="muted">{part}</Text>{/if}
		{#if i === 0}<Input {id} type="number" size="sm" mono {width} bind:value {...rest} />{/if}
	{/each}
</label>

<style>
	label {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-2);
		white-space: nowrap;
	}
</style>
