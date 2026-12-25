<script lang="ts">
	import { untrack } from 'svelte';
	import { Input, Switch, Text, Textarea } from '@dorsk/tsumikit';
	import type { ContextMatch } from '@bindings/ContextMatch';
	import { m } from '#lib/paraglide/messages.js';
	import { foreignMachines, parsePaths, reachOf, toggleIn } from './context.logic';
	import { MINE, reachedMachines, targetsOf, type RailOwner, type World } from './coverage.logic';
	import { setReach, toggleTarget, type TargetColumn } from './targets.logic';
	import Chip from './Chip.svelte';
	import Segments from './Segments.svelte';

	let {
		match = $bindable(),
		kind,
		owner,
		world,
		isAdmin,
		groups,
		owners,
		labels,
		harnesses,
		showMachines,
		showLabels,
		name = (id) => id
	}: {
		match: ContextMatch;
		kind: string;
		/** The entry's owner, whose machines the default reach covers. */
		owner: string;
		world: World;
		isAdmin: boolean;
		groups: TargetColumn[];
		owners: RailOwner[];
		labels: { id: string; name: string }[];
		harnesses: { id: string; label: string }[];
		showMachines: boolean;
		showLabels: boolean;
		name?: (id: string) => string;
	} = $props();

	const wide = $derived(reachOf(match) === 'all_users');
	const picked = $derived(targetsOf(match));
	const visibleOwners = $derived(owners.filter((o) => o.owner === owner || wide));
	const foreign = $derived(wide ? [] : foreignMachines(match, world.machines, owner));
	const reached = $derived(reachedMachines({ user_id: owner, match, kind }, world));
	let pathsText = $state(untrack(() => match.paths.join('\n')));
	const commaList = (text: string) =>
		text
			.split(',')
			.map((v) => v.trim())
			.filter(Boolean);
	const others = $derived(owner !== world.me);
	/** A group is its maker's own, so another user's entry cannot name mine. */
	const usable = $derived(others ? groups.filter((g) => g.kind === 'builtin' || picked.includes(g.id)) : groups);
	const reachOptions = $derived([
		{ value: 'owner', label: others ? name(MINE) : m.context_page_reach_mine() },
		{ value: 'all_users', label: m.context_page_reach_all() }
	]);
</script>

{#snippet chip(id: string, label: string, on: boolean, toggle: () => void)}
	<Chip {id} {label} pressed={on} onclick={toggle} />
{/snippet}

<div class="tab" data-applies>
	{#if showMachines}
		{#if isAdmin}
			<div class="sec">{m.context_page_reach_label()}</div>
			<Segments
				accent
				options={reachOptions}
				label={m.context_page_reach_label()}
				bind:value={() => reachOf(match), (v) => (match = setReach(match, v as 'owner' | 'all_users'))}
			/>
		{/if}
		<div class="sec">{m.context_page_groups()}</div>
		<div class="chips">
			{#each usable as g (g.id)}
				{@render chip(g.id, others ? name(g.id) : g.name, picked.includes(g.id), () => (match = toggleTarget(match, g.id, g.kind)))}
			{/each}
		</div>
		{#each visibleOwners as o (o.owner)}
			<div class="sec">{o.label}</div>
			<div class="chips">
				{#each o.machines as mc (mc.id)}
					{@render chip(mc.id, mc.name, match.machines.includes(mc.id), () => (match = toggleTarget(match, mc.id, 'machine')))}
				{/each}
			</div>
		{/each}
		{#if foreign.length}
			<Text size="xs" tone="danger" data-foreign>{m.context_page_foreign({ count: foreign.length })}</Text>
		{/if}
	{/if}

	<div class="sec">{m.context_page_only_when_title()}</div>
	<Textarea
		mono
		rows={2}
		aria-label={m.context_page_paths()}
		placeholder={m.context_page_paths_placeholder()}
		value={pathsText}
		oninput={(e) => {
			pathsText = (e.currentTarget as HTMLTextAreaElement).value;
			match = { ...match, paths: parsePaths(pathsText) };
		}}
	/>
	{#if showLabels && labels.length}
		<Text size="xs" tone="muted">{m.context_page_labels()}</Text>
		<div class="chips">
			{#each labels as l (l.id)}
				{@render chip(l.id, l.name, match.labels.includes(l.id), () => (match = { ...match, labels: toggleIn(match.labels, l.id) }))}
			{/each}
		</div>
	{/if}
	<Text size="xs" tone="muted">{m.context_page_harnesses()}</Text>
	<div class="chips">
		{#each harnesses as h (h.id)}
			{@render chip(h.id, h.label, match.adapters.includes(h.id), () => (match = { ...match, adapters: toggleIn(match.adapters, h.id) }))}
		{/each}
	</div>
	<Switch
		size="sm"
		labelVisible
		label={m.context_page_dispatch()}
		bind:checked={() => !!match.dispatch, (v: boolean) => (match = { ...match, dispatch: v })}
	/>
	{#if match.dispatch}
		<Input
			size="sm"
			aria-label={m.context_page_dispatchers()}
			placeholder={m.context_page_dispatchers()}
			value={(match.dispatchers ?? []).join(', ')}
			onchange={(e) => (match = { ...match, dispatchers: commaList((e.currentTarget as HTMLInputElement).value) })}
		/>
		<Input
			size="sm"
			aria-label={m.context_page_profiles()}
			placeholder={m.context_page_profiles()}
			value={(match.profiles ?? []).join(', ')}
			onchange={(e) => (match = { ...match, profiles: commaList((e.currentTarget as HTMLInputElement).value) })}
		/>
	{/if}

	{#if showMachines}
		<div class="sec">{m.context_page_result()}</div>
		<Text size="sm" tone="muted" data-result>
			{reached.length
				? m.context_page_reaches({ count: reached.length, total: world.machines.length, names: reached.map((r) => r.name).join(', ') })
				: m.context_page_reaches_none()}
		</Text>
	{/if}
</div>

<style>
	.tab {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		min-width: 0;
	}
	.sec {
		margin-top: var(--sp-1);
		font-size: var(--fs-2xs);
		font-weight: var(--fw-semibold);
		letter-spacing: 0.05em;
		text-transform: uppercase;
		color: var(--text-faint);
	}
	.chips {
		display: flex;
		flex-wrap: wrap;
		gap: var(--sp-1);
		min-width: 0;
	}
</style>
