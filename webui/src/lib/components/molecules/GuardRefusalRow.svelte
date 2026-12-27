<script lang="ts">
	import { Checkbox } from '@dorsk/tsumikit';
	import type { RefusedRow } from '#lib/guardRefusals.ts';

	let { row, chosen, onchoose }: { row: RefusedRow; chosen: boolean; onchoose: (chosen: boolean) => void } = $props();
</script>

<li class="row" class:chosen data-journey="guard-refusal" data-forbidden={row.forbidden || undefined}>
	<span class="box">
		{#if row.needs}
			<Checkbox size="sm" label={row.name} labelHidden checked={chosen} onchange={() => onchoose(!chosen)} />
		{/if}
	</span>
	<span class="name" class:code={row.code} title={row.title || undefined}>{row.name}</span>
	<span class="why" class:forbidden={row.forbidden}>{row.why}</span>
	<span class="calls">{row.calls}</span>
</li>

<style>
	.chosen {
		background: color-mix(in srgb, var(--accent) 12%, transparent);
	}
	.row {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-height: 1.75rem;
		padding: 0 var(--sp-3) 0 var(--sp-2);
		font-size: var(--fs-sm);
	}
	.box {
		display: grid;
		place-items: center;
		flex: none;
		width: 1.75rem;
	}
	.name {
		flex: 0 1 auto;
		min-width: 4ch;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.code {
		font-family: var(--font-mono);
	}
	.why {
		flex: 1 1 0;
		min-width: max-content;
		font-size: var(--fs-xs);
		color: var(--text-muted);
		white-space: nowrap;
	}
	.forbidden {
		color: var(--warn);
	}
	.calls {
		flex: none;
		font-variant-numeric: tabular-nums;
	}
	@media (pointer: coarse) {
		.row {
			min-height: 2.75rem;
		}
		.box {
			width: 2.75rem;
			height: 2.75rem;
		}
	}
</style>
