<script lang="ts">
	// Every page opens the same way: the title on the left, its primary
	// actions flush right, at one size and one spacing (the Sessions bar is
	// the reference). Explanatory copy goes in `info`, never under the title.
	import type { Snippet } from 'svelte';
	import { Heading, Icon, Tooltip } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let { title, info, children }: { title: string; info?: string; children?: Snippet } = $props();
</script>

<div class="head" data-pagehead>
	<Heading level={1} size="xl" style="flex:none">{title}</Heading>
	{#if info}
		<Tooltip text={info} placement="bottom" inline maxWidth="22rem">
			{#snippet trigger()}
				<span class="info" role="img" tabindex="0" aria-label={m.pagehead_info()} data-pagehead-info>
					<Icon name="info" size={16} />
				</span>
			{/snippet}
		</Tooltip>
	{/if}
	<span class="spacer"></span>
	{@render children?.()}
</div>

<style>
	.head {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: var(--sp-2);
		min-height: var(--control-height-default);
		margin-bottom: var(--sp-4);
	}
	.info {
		display: inline-flex;
		color: var(--text-faint);
		border-radius: var(--radius-sm);
	}
	.info:focus-visible {
		outline: 2px solid var(--accent);
		outline-offset: 2px;
	}
	.spacer {
		flex: 1;
	}
</style>
