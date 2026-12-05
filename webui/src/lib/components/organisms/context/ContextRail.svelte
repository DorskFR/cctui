<script lang="ts">
	import { Button, Input } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import type { RailOwner } from './coverage.logic';
	import type { TargetColumn } from './targets.logic';

	let {
		total,
		target,
		groups,
		owners,
		count,
		onpick,
		oncreate
	}: {
		total: number;
		target: string | null;
		/** Built-ins first, then the user's groups. */
		groups: TargetColumn[];
		owners: RailOwner[];
		count: (target: string) => number;
		onpick: (target: string | null) => void;
		oncreate: (name: string) => Promise<boolean>;
	} = $props();

	let adding = $state(false);
	let draft = $state('');
	let saving = $state(false);

	async function create(value: string) {
		const name = value.trim();
		if (!name || saving) return;
		saving = true;
		const ok = await oncreate(name);
		saving = false;
		if (ok) {
			adding = false;
			draft = '';
		}
	}
</script>

{#snippet row(id: string | null, label: string, n: number, mark: 'group' | 'up' | 'down' | null)}
	<button
		type="button"
		class="t"
		class:on={target === id}
		aria-pressed={target === id}
		data-target={id ?? 'all'}
		title={label}
		onclick={() => onpick(id)}
	>
		{#if mark}<span class="mark {mark}"></span>{/if}
		<span class="nm">{label}</span>
		<span class="c">{n}</span>
	</button>
{/snippet}

<nav class="rail" aria-label={m.context_page_rail_label()} data-context-rail>
	{@render row(null, m.context_page_all_entries(), total, null)}
	{#if groups.length}
		<h2>
			<span>{m.context_page_groups()}</span>
			<Button size="sm" variant="link" onclick={() => (adding = true)}>{m.context_page_new_group()}</Button>
		</h2>
		{#each groups as g (g.id)}
			{@render row(g.id, g.name, count(g.id), 'group')}
		{/each}
		{#if !adding}
			<button type="button" class="t newg" onclick={() => (adding = true)}>{m.context_page_new_group()}</button>
		{/if}
		{#if adding}
			<div class="add">
				<Input
					size="sm"
					autofocus
					bind:value={draft}
					disabled={saving}
					aria-label={m.context_page_group_name()}
					placeholder={m.context_page_group_name_placeholder()}
					onenter={create}
					onkeydown={(e) => {
						if (e.key === 'Escape') adding = false;
					}}
				/>
			</div>
		{/if}
	{/if}
	{#each owners as o (o.owner)}
		<h2><span>{o.label}</span></h2>
		{#each o.machines as mc (mc.id)}
			{@render row(mc.id, mc.name, count(mc.id), mc.online ? 'up' : 'down')}
		{/each}
	{/each}
</nav>

<style>
	.rail {
		display: flex;
		flex-direction: column;
		min-height: 0;
		overflow: auto;
		padding: var(--sp-1) 0 var(--sp-3);
		background: var(--bg-elevated);
		border-radius: var(--r-md);
	}
	h2 {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--sp-2);
		margin: var(--sp-3) var(--sp-3) var(--sp-0-5);
		min-height: 1.5rem;
		font-size: var(--fs-2xs);
		font-weight: var(--fw-semibold);
		letter-spacing: 0.05em;
		text-transform: uppercase;
		color: var(--text-faint);
	}
	h2 span {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.t {
		all: unset;
		box-sizing: border-box;
		display: flex;
		align-items: center;
		gap: var(--sp-1-5);
		width: 100%;
		min-height: 1.625rem;
		padding: 0 var(--sp-3);
		color: var(--text-muted);
		cursor: pointer;
	}
	.t:hover {
		background: var(--bg-elevated-2);
	}
	.t.on {
		background: var(--bg-elevated-2);
		color: var(--text);
		box-shadow: inset 2px 0 var(--accent);
	}
	.t:focus-visible {
		outline: var(--focus-ring);
		outline-offset: -2px;
	}
	.nm {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.c {
		flex: none;
		font-size: var(--fs-xs);
		font-variant-numeric: tabular-nums;
		color: var(--text-faint);
	}
	.mark {
		flex: none;
		width: 0.375rem;
		height: 0.375rem;
		border-radius: 50%;
		background: var(--text-faint);
	}
	.mark.up {
		background: var(--ok);
	}
	.mark.group {
		border-radius: 1px;
		background: var(--c-violet);
	}
	.add {
		padding: var(--sp-1) var(--sp-3);
	}
	.newg {
		display: none;
	}
	@media (max-width: 63.999rem) {
		.rail {
			flex-direction: row;
			overflow-x: auto;
			overflow-y: hidden;
			gap: var(--sp-1);
			padding: var(--sp-1);
		}
		h2 {
			display: none;
		}
		.t {
			width: auto;
			flex: none;
			max-width: 14rem;
			min-height: 2.75rem;
			border-radius: var(--r-pill);
			background: var(--bg-elevated-2);
		}
		.t.on {
			box-shadow: inset 0 0 0 1px var(--accent);
		}
		.newg {
			display: flex;
			color: var(--accent);
		}
		.add {
			flex: none;
			width: 12rem;
			align-self: center;
		}
	}
</style>
