<script lang="ts">
	import type { Snippet } from 'svelte';

	let { children }: { children: Snippet } = $props();
</script>

<div class="sl" data-testid="row-frame"><div class="sl-in">{@render children()}</div></div>

<style>
	/* Rows draw their own bottom hairline; the last one is clipped under the frame. */
	.sl {
		border: 1px solid var(--border);
		border-radius: var(--r-md);
		overflow: hidden;
		background: var(--bg-elevated);
	}
	.sl-in {
		margin-bottom: -1px;
	}
</style>
