<script lang="ts">
	let {
		options,
		value = $bindable(),
		label,
		scroll = false,
		accent = false
	}: {
		options: { value: string; label: string; count?: number }[];
		value: string;
		label: string;
		/** One row that scrolls sideways instead of wrapping. */
		scroll?: boolean;
		/** Fill the selected segment with the accent colour. */
		accent?: boolean;
	} = $props();

	function onkeydown(e: KeyboardEvent) {
		const step = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
		if (!step) return;
		e.preventDefault();
		const i = options.findIndex((o) => o.value === value);
		const next = options[(i + step + options.length) % options.length];
		value = next.value;
		const group = e.currentTarget as HTMLElement;
		queueMicrotask(() => group.querySelector<HTMLElement>('[aria-checked="true"]')?.focus());
	}
</script>

<!-- svelte-ignore a11y_interactive_supports_focus -->
<div class="seg" class:scroll class:accent role="radiogroup" aria-label={label} {onkeydown}>
	{#each options as o (o.value)}
		<button
			type="button"
			role="radio"
			aria-checked={value === o.value}
			tabindex={value === o.value ? 0 : -1}
			onclick={() => (value = o.value)}
		>
			{o.label}{#if o.count !== undefined}<span class="n">{o.count}</span>{/if}
		</button>
	{/each}
</div>

<style>
	.seg {
		display: inline-flex;
		gap: 1px;
		padding: 2px;
		min-width: 0;
		border-radius: var(--r-sm);
		background: var(--bg-elevated);
	}
	.seg.scroll {
		overflow-x: auto;
		scrollbar-width: none;
	}
	button {
		all: unset;
		flex: none;
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1);
		height: 1.5rem;
		padding: 0 var(--sp-2);
		border-radius: var(--r-xs);
		color: var(--text-muted);
		font-size: var(--fs-sm);
		white-space: nowrap;
		cursor: pointer;
	}
	button:hover {
		color: var(--text);
	}
	button[aria-checked='true'] {
		background: var(--bg-elevated-2);
		color: var(--text);
	}
	.accent button[aria-checked='true'] {
		background: var(--accent);
		color: var(--text-on-accent);
	}
	.accent button[aria-checked='true'] .n {
		color: inherit;
	}
	button:focus-visible {
		outline: var(--focus-ring);
	}
	.n {
		color: var(--text-faint);
		font-size: var(--fs-xs);
		font-variant-numeric: tabular-nums;
	}
	@media (pointer: coarse) {
		button {
			height: 2.75rem;
		}
	}
</style>
