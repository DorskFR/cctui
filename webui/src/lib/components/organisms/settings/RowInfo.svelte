<script lang="ts">
	import { Tooltip } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let { text }: { text: string } = $props();
</script>

<Tooltip {text} inline maxWidth="20rem">
	{#snippet trigger()}
		<button type="button" class="info" aria-label={m.settings_row_more_info()} title={text}>ⓘ</button>
	{/snippet}
</Tooltip>

<style>
	.info {
		all: unset;
		cursor: help;
		color: var(--text-faint);
		font-size: 0.875em;
		line-height: 1;
	}
	.info:focus-visible {
		outline: 2px solid var(--accent);
		outline-offset: 2px;
		border-radius: var(--r-sm);
	}
</style>
