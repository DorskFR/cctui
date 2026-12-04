<script lang="ts">
	import { Text } from '@dorsk/tsumikit';
	import type { ContextItem } from '@bindings/ContextItem';
	import { m } from '#lib/paraglide/messages.js';
	import { coverTarget, isBuiltin, type World } from './coverage.logic';
	import type { TargetColumn as MatrixColumn } from './targets.logic';
	import EntryLabel from './EntryLabel.svelte';

	let {
		rows,
		columns,
		world,
		selected,
		target,
		name,
		onopen,
		onpick,
		ontoggle
	}: {
		rows: ContextItem[];
		columns: MatrixColumn[];
		world: World;
		selected: string | null;
		target: string | null;
		name: (id: string) => string;
		onopen: (id: string) => void;
		onpick: (target: string) => void;
		ontoggle: (item: ContextItem, column: MatrixColumn) => void;
	} = $props();

	const firstMachine = $derived(columns.findIndex((c) => c.kind === 'machine'));
	const tip = (item: ContextItem, col: MatrixColumn) => {
		const cover = coverTarget(item, col.id, world);
		if (!cover) return m.context_page_matrix_not_applied();
		return cover.how === 'direct' ? m.context_page_matrix_direct() : m.context_page_via({ name: name(cover.via) });
	};
</script>

<div class="legend">
	<span><i class="k d"></i>{m.context_page_matrix_direct()}</span>
	<span><i class="k g"></i>{m.context_page_matrix_inherited()}</span>
	<span><i class="k d e"></i><i class="k g e"></i>{m.context_page_matrix_enforced()}</span>
	<Text size="xs" tone="faint">{m.context_page_matrix_help()}</Text>
</div>
<div class="scroll">
	<table data-context-matrix>
		<thead>
			<tr>
				<th class="ti">{m.context_page_col_entry()}</th>
				{#each columns as col, n (col.id)}
					<th class="v" class:grp={col.kind !== 'machine'} class:sep={n === firstMachine} class:on={target === col.id}>
						<button type="button" class="pick" title={col.name} onclick={() => onpick(col.id)}><span>{col.name}</span></button>
					</th>
				{/each}
				<th class="rest"></th>
			</tr>
		</thead>
		<tbody>
			{#each rows as item (item.id)}
				<tr class:on={selected === item.id} class:off={!item.enabled}>
					<td class="ti">
						<button type="button" class="open" onclick={() => onopen(item.id)}><EntryLabel {item} title={false} /></button>
					</td>
					{#each columns as col, n (col.id)}
						{@const cover = coverTarget(item, col.id, world)}
						<td class="c" class:sep={n === firstMachine}>
							<button
								type="button"
								class="cell"
								title={tip(item, col)}
								aria-label={`${item.name} · ${col.name}: ${tip(item, col)}`}
								disabled={isBuiltin(col.id)}
								data-cell={`${item.name}|${col.id}`}
								onclick={() => ontoggle(item, col)}
							>
								{#if cover}<i class="k {cover.how === 'direct' ? 'd' : 'g'}" class:e={item.kind === 'rule'}></i>{/if}
							</button>
						</td>
					{/each}
					<td class="rest"></td>
				</tr>
			{/each}
		</tbody>
	</table>
</div>

<style>
	.legend {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sp-2) var(--sp-4);
		padding: var(--sp-1) var(--sp-3);
		background: var(--bg-elevated);
		color: var(--text-muted);
		font-size: var(--fs-xs);
	}
	.legend span {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1);
	}
	.scroll {
		flex: 1;
		min-height: 0;
		overflow: auto;
	}
	table {
		border-collapse: collapse;
	}
	th {
		position: sticky;
		top: 0;
		z-index: 2;
		background: var(--bg);
		border-bottom: 1px solid var(--border);
		font-size: var(--fs-xs);
		font-weight: var(--fw-medium);
		color: var(--text-faint);
		text-align: left;
	}
	th.ti {
		left: 0;
		z-index: 3;
		padding: 0 var(--sp-2);
		vertical-align: bottom;
	}
	th.v {
		width: 1.875rem;
		min-width: 1.875rem;
		height: 7rem;
		vertical-align: bottom;
		padding: 0 0 var(--sp-1);
	}
	th.v.grp {
		color: var(--c-violet);
	}
	th.v.on {
		background: var(--bg-elevated-2);
	}
	.sep {
		border-left: 1px solid var(--border);
	}
	.pick {
		all: unset;
		cursor: pointer;
		display: flex;
		justify-content: center;
		width: 100%;
		max-height: 6.5rem;
		overflow: hidden;
	}
	.pick span {
		writing-mode: vertical-rl;
		transform: rotate(180deg);
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
		max-height: 6.5rem;
	}
	.pick:hover,
	.pick:focus-visible {
		color: var(--text);
	}
	td {
		height: 1.875rem;
		border-bottom: 1px solid color-mix(in srgb, var(--border) 50%, transparent);
	}
	td.ti {
		position: sticky;
		left: 0;
		z-index: 1;
		min-width: 12rem;
		max-width: 20rem;
		padding: 0 var(--sp-2);
		background: var(--bg);
	}
	tr.on td.ti {
		background: var(--bg-elevated-2);
	}
	tr.off td.ti {
		opacity: 0.5;
	}
	td.c {
		width: 1.875rem;
		padding: 0;
		text-align: center;
	}
	.rest {
		width: 100%;
	}
	.open,
	.cell {
		all: unset;
		cursor: pointer;
		display: flex;
		align-items: center;
		min-width: 0;
		min-height: 1.5rem;
	}
	.open {
		max-width: 20rem;
		overflow: hidden;
	}
	.cell {
		justify-content: center;
		width: 100%;
		height: 1.875rem;
	}
	.cell:hover:not(:disabled) {
		background: var(--bg-elevated-2);
	}
	.cell:disabled {
		cursor: default;
	}
	.open:focus-visible,
	.cell:focus-visible {
		outline: var(--focus-ring);
	}
	.k {
		display: inline-block;
		width: 0.625rem;
		height: 0.625rem;
		border-radius: 50%;
	}
	.k.d {
		background: var(--c-blue);
	}
	.k.g {
		border: 1.5px solid var(--c-blue);
		opacity: 0.8;
	}
	.k.d.e {
		background: var(--c-violet);
	}
	.k.g.e {
		border-color: var(--c-violet);
	}
</style>
