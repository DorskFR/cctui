<script lang="ts">
	import type { Snippet } from 'svelte';

	let {
		kind = 'muted',
		why = false,
		title,
		children
	}: {
		kind?: 'builtin' | 'group' | 'machine' | 'when' | 'warn' | 'muted';
		/** Outlined: the target that makes an entry apply to the selected one. */
		why?: boolean;
		title?: string;
		children: Snippet;
	} = $props();
</script>

<span class="pill {kind}" class:why {title} data-pill={kind} data-why={why ? '' : undefined}>{@render children()}</span>

<style>
	.pill {
		display: block;
		flex: none;
		max-width: 14rem;
		height: 1.125rem;
		padding: 0 var(--sp-1-5);
		border-radius: var(--r-pill);
		background: var(--bg-elevated-2);
		color: var(--text-muted);
		font-size: var(--fs-2xs);
		line-height: 1.125rem;
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
	}
	.builtin {
		color: var(--text);
	}
	.group {
		color: var(--c-violet);
	}
	.machine {
		color: var(--c-blue);
	}
	.when {
		flex: 0 1 auto;
		min-width: 1.75rem;
		background: none;
		box-shadow: inset 0 0 0 1px var(--border);
		font-family: var(--font-mono);
	}
	.warn {
		border-radius: var(--r-xs);
		background: color-mix(in srgb, var(--c-amber) 15%, transparent);
		color: var(--c-amber);
	}
	.muted {
		border-radius: var(--r-xs);
	}
	.why {
		box-shadow: inset 0 0 0 1px currentColor;
	}
</style>
