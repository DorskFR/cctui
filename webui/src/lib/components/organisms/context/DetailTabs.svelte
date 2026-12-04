<script lang="ts">
	let {
		tabs,
		value = $bindable(),
		label
	}: {
		tabs: { id: string; label: string; count?: number }[];
		value: string;
		label: string;
	} = $props();

	function onkeydown(e: KeyboardEvent) {
		const step = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
		if (!step) return;
		e.preventDefault();
		const i = tabs.findIndex((t) => t.id === value);
		value = tabs[(i + step + tabs.length) % tabs.length].id;
		const list = e.currentTarget as HTMLElement;
		queueMicrotask(() => list.querySelector<HTMLElement>('[aria-selected="true"]')?.focus());
	}
</script>

<!-- svelte-ignore a11y_interactive_supports_focus -->
<div class="tabs" role="tablist" aria-label={label} {onkeydown}>
	{#each tabs as t (t.id)}
		<button
			type="button"
			role="tab"
			aria-selected={value === t.id}
			tabindex={value === t.id ? 0 : -1}
			onclick={() => (value = t.id)}
		>
			{t.label}{#if t.count !== undefined}<span class="n">{t.count}</span>{/if}
		</button>
	{/each}
</div>

<style>
	.tabs {
		display: flex;
		gap: var(--sp-0-5);
		padding: 0 var(--sp-3);
		border-bottom: 1px solid var(--border);
	}
	button {
		all: unset;
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1);
		height: 1.75rem;
		padding: 0 var(--sp-2);
		margin-bottom: -1px;
		border-bottom: 2px solid transparent;
		color: var(--text-muted);
		font-size: var(--fs-sm);
		white-space: nowrap;
		cursor: pointer;
	}
	button:hover {
		color: var(--text);
	}
	button[aria-selected='true'] {
		border-bottom-color: var(--accent);
		color: var(--text);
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
