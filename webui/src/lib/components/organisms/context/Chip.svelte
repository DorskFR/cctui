<script lang="ts">
	import { Icon } from '@dorsk/tsumikit';

	let {
		label,
		pressed,
		disabled = false,
		id,
		onclick
	}: {
		label: string;
		pressed: boolean;
		disabled?: boolean;
		id?: string;
		onclick: () => void;
	} = $props();
</script>

<button type="button" class="chip" aria-pressed={pressed} {disabled} title={label} data-chip={id} {onclick}>
	{#if pressed}<Icon name="check" size={12} />{/if}<span class="nm">{label}</span>
</button>

<style>
	.chip {
		all: unset;
		box-sizing: border-box;
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1);
		max-width: 100%;
		min-height: 1.75rem;
		padding: 0 var(--sp-2);
		border: 1px solid var(--border);
		border-radius: var(--r-pill);
		color: var(--text-muted);
		font-size: var(--fs-sm);
		cursor: pointer;
	}
	.chip:hover:not(:disabled) {
		color: var(--text);
		border-color: var(--text-faint);
	}
	.chip[aria-pressed='true'] {
		border-color: var(--accent);
		background: var(--accent);
		color: var(--text-on-accent);
		font-weight: var(--fw-semibold);
	}
	.chip:focus-visible {
		outline: var(--focus-ring);
		outline-offset: 1px;
	}
	.chip:disabled {
		opacity: var(--disabled-opacity);
		cursor: not-allowed;
	}
	.nm {
		min-width: 0;
		overflow-wrap: anywhere;
	}
	@media (pointer: coarse) {
		.chip {
			min-height: 2.75rem;
		}
	}
</style>
