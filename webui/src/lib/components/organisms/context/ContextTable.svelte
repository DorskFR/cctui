<script lang="ts">
	import { Checkbox, Text } from '@dorsk/tsumikit';
	import type { ContextItem } from '@bindings/ContextItem';
	import { m } from '#lib/paraglide/messages.js';
	import { ago, bodyBytes, formatSize } from './context.logic';
	import { coverTarget, type SortKey, type World } from './coverage.logic';
	import EntryLabel from './EntryLabel.svelte';
	import TargetPills from './TargetPills.svelte';

	let {
		rows,
		selected,
		checked,
		sort = $bindable(),
		target,
		world,
		compact,
		isGroup,
		name,
		labelName,
		owner = () => null,
		nameOn = () => name,
		onopen,
		oncheck,
		onenforce
	}: {
		rows: ContextItem[];
		selected: string | null;
		checked: ReadonlySet<string>;
		sort: SortKey;
		target: string | null;
		world: World;
		/** The detail pane is open: drop the least useful columns. */
		compact: boolean;
		isGroup: (id: string) => boolean;
		name: (id: string) => string;
		labelName: (id: string) => string;
		/** The other user an entry belongs to. */
		owner?: (item: ContextItem) => string | null;
		/** Target names as they read on one entry. */
		nameOn?: (item: ContextItem) => (id: string) => string;
		onopen: (id: string) => void;
		oncheck: (ids: string[], on: boolean) => void;
		onenforce: (item: ContextItem, on: boolean) => void;
	} = $props();

	const now = Date.now();
	const allChecked = $derived(rows.length > 0 && rows.every((r) => checked.has(r.id)));
	const author = (i: ContextItem) => {
		const by = i.updated_by_session ?? i.created_by_session;
		return by ? m.context_page_by_session({ session: by.slice(0, 8) }) : (owner(i) ?? m.context_page_by_you());
	};
	const COLS: { key: SortKey; label: () => string; cls: string }[] = [
		{ key: 'enforced', label: m.context_page_col_enforced, cls: 'c-enf' },
		{ key: 'slug', label: m.context_page_col_entry, cls: 'c-entry' }
	];
	const NUM: { key: SortKey; label: () => string; cls: string }[] = [
		{ key: 'version', label: m.context_page_col_rev, cls: 'c-rev hm' },
		{ key: 'size', label: m.context_page_col_size, cls: 'c-size hm hd' },
		{ key: 'updated', label: m.context_page_col_updated, cls: 'c-upd hm' }
	];
</script>

{#snippet head(col: { key: SortKey; label: () => string; cls: string })}
	<th class={col.cls} aria-sort={sort === col.key ? 'descending' : undefined}>
		<button type="button" class="sort" class:on={sort === col.key} onclick={() => (sort = col.key)}>
			{col.label()}{sort === col.key ? ' ↓' : ''}
		</button>
	</th>
{/snippet}

<div class="scroll">
	<table class="ls" class:compact data-context-table>
		<thead>
			<tr>
				<th class="c-check">
					<Checkbox
						size="sm"
						labelHidden
						label={m.context_page_check_all()}
						bind:checked={() => allChecked, (v: boolean) => oncheck(rows.map((r) => r.id), v)}
					/>
				</th>
				{#each COLS as col (col.key)}{@render head(col)}{/each}
				<th class="c-ap">{target ? m.context_page_col_via() : m.context_page_col_applies()}</th>
				{#each NUM as col (col.key)}{@render head(col)}{/each}
				<th class="c-by hm hd">{m.context_page_col_by()}</th>
			</tr>
		</thead>
		<tbody>
			{#each rows as item (item.id)}
				{@const cover = target ? coverTarget(item, target, world) : null}
				<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
				<tr
					class:on={selected === item.id}
					class:off={!item.enabled}
					data-row={item.name}
					onclick={() => onopen(item.id)}
				>
					<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
					<td class="c-check" onclick={(e) => e.stopPropagation()}>
						<Checkbox
							size="sm"
							labelHidden
							label={m.context_page_check_one({ slug: item.name })}
							bind:checked={() => checked.has(item.id), (v: boolean) => oncheck([item.id], v)}
						/>
					</td>
					<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
					<td class="c-enf" onclick={(e) => e.stopPropagation()}>
						{#if item.kind === 'prompt'}
							<Text size="xs" tone="faint">{m.context_page_enforced_na()}</Text>
						{:else}
							<button
								type="button"
								class="enf"
								role="switch"
								aria-checked={item.kind === 'rule'}
								aria-label={m.context_page_enforce_one({ slug: item.name })}
								onclick={() => onenforce(item, item.kind !== 'rule')}
							>
								{item.kind === 'rule' ? m.context_page_col_enforced() : m.context_page_enforced_off()}
							</button>
						{/if}
					</td>
					<td class="c-entry">
						<button type="button" class="open" onclick={() => onopen(item.id)}>
							<EntryLabel {item} owner={owner(item)} />
						</button>
					</td>
					<td class="c-ap">
						<TargetPills match={item.match} {isGroup} name={nameOn(item)} {labelName} why={cover?.via ?? null} />
					</td>
					<td class="num hm">v{item.version}</td>
					<td class="num hm hd">{formatSize(bodyBytes(item.body))}</td>
					<td class="num hm"><time datetime={item.updated_at} title={new Date(item.updated_at).toLocaleString()}>{ago(item.updated_at, now)}</time></td>
					<td class="by hm hd">{author(item)}</td>
				</tr>
			{/each}
		</tbody>
	</table>
	{#if !rows.length}
		<div class="empty"><Text tone="faint">{m.context_page_nothing()}</Text></div>
	{/if}
</div>

<style>
	.scroll {
		flex: 1;
		min-height: 0;
		overflow: auto;
	}
	table {
		width: 100%;
		border-collapse: collapse;
		table-layout: fixed;
	}
	th {
		position: sticky;
		top: 0;
		z-index: 2;
		height: 1.75rem;
		padding: 0 var(--sp-2);
		background: var(--bg);
		border-bottom: 1px solid var(--border);
		text-align: left;
		font-size: var(--fs-xs);
		font-weight: var(--fw-medium);
		color: var(--text-faint);
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
	}
	.sort {
		all: unset;
		cursor: pointer;
		min-height: 1.5rem;
	}
	.sort:hover,
	.sort.on {
		color: var(--text);
	}
	.sort:focus-visible {
		outline: var(--focus-ring);
	}
	td {
		height: 1.875rem;
		padding: 0 var(--sp-2);
		border-bottom: 1px solid color-mix(in srgb, var(--border) 50%, transparent);
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
	}
	tbody tr {
		cursor: pointer;
	}
	tbody tr:hover td {
		background: var(--bg-elevated);
	}
	tbody tr.on td {
		background: var(--bg-elevated-2);
	}
	tr.off .c-entry,
	tr.off .c-ap {
		opacity: 0.5;
	}
	.enf {
		all: unset;
		box-sizing: border-box;
		display: block;
		width: 4rem;
		height: 1.125rem;
		border-radius: var(--r-xs);
		color: var(--text-faint);
		font-size: var(--fs-2xs);
		line-height: 1.125rem;
		text-align: center;
		cursor: pointer;
	}
	.enf[aria-checked='true'] {
		background: color-mix(in srgb, var(--c-violet) 15%, transparent);
		color: var(--c-violet);
		font-weight: var(--fw-semibold);
	}
	.enf:hover {
		box-shadow: inset 0 0 0 1px var(--border);
	}
	.enf:focus-visible {
		outline: var(--focus-ring);
	}
	.c-check {
		width: 2rem;
	}
	.c-enf {
		width: 5.25rem;
	}
	.c-ap {
		width: 30%;
	}
	.c-rev {
		width: 3rem;
	}
	.c-size {
		width: 4.5rem;
	}
	.c-upd {
		width: 6rem;
	}
	.c-by {
		width: 8.5rem;
	}
	.num {
		text-align: right;
		font-variant-numeric: tabular-nums;
		color: var(--text-muted);
		font-size: var(--fs-xs);
	}
	th.c-rev,
	th.c-size,
	th.c-upd {
		text-align: right;
	}
	.by {
		color: var(--text-faint);
		font-size: var(--fs-xs);
	}
	.open {
		all: unset;
		display: flex;
		width: 100%;
		min-width: 0;
		min-height: 1.5rem;
		align-items: center;
		cursor: pointer;
	}
	.open:focus-visible {
		outline: var(--focus-ring);
	}
	.compact .hd {
		display: none;
	}
	.empty {
		padding: var(--sp-8);
		text-align: center;
	}
	@media (max-width: 63.999rem) {
		.hm,
		.c-ap {
			display: none;
		}
		td {
			height: 2.75rem;
		}
	}
</style>
