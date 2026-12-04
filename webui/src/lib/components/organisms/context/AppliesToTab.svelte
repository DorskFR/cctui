<script lang="ts">
	import { untrack } from 'svelte';
	import { Button, Input, SegmentedControl, Switch, Text, Textarea } from '@dorsk/tsumikit';
	import type { ContextMatch } from '@bindings/ContextMatch';
	import { m } from '#lib/paraglide/messages.js';
	import { foreignMachines, parsePaths, reachOf, toggleIn } from './context.logic';
	import { reachedMachines, targetsOf, type RailOwner, type World } from './coverage.logic';
	import { setReach, toggleTarget, type TargetColumn } from './targets.logic';

	let {
		match = $bindable(),
		owner,
		world,
		isAdmin,
		groups,
		owners,
		labels,
		harnesses,
		showMachines,
		showLabels
	}: {
		match: ContextMatch;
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
	} = $props();

	const wide = $derived(reachOf(match) === 'all_users');
	const picked = $derived(targetsOf(match));
	const visibleOwners = $derived(owners.filter((o) => o.owner === world.me || wide));
	const foreign = $derived(wide ? [] : foreignMachines(match, world.machines, world.me));
	const reached = $derived(reachedMachines({ user_id: owner, match }, world));
	let pathsText = $state(untrack(() => match.paths.join('\n')));
	const commaList = (text: string) =>
		text
			.split(',')
			.map((v) => v.trim())
			.filter(Boolean);
	const reachOptions = $derived([
		{ value: 'owner', label: m.context_page_reach_mine() },
		{ value: 'all_users', label: m.context_page_reach_all() }
	]);
</script>

{#snippet chip(id: string, label: string, on: boolean, toggle: () => void)}
	<Button size="sm" chip pressed={on} title={label} data-chip={id} onclick={toggle}><span class="nm">{label}</span></Button>
{/snippet}

<div class="tab" data-applies>
	{#if showMachines}
		{#if isAdmin}
			<div class="sec">{m.context_page_reach_label()}</div>
			<SegmentedControl
				size="sm"
				options={reachOptions}
				label={m.context_page_reach_label()}
				bind:value={() => reachOf(match), (v) => (match = setReach(match, v as 'owner' | 'all_users'))}
			/>
		{/if}
		<div class="sec">{m.context_page_groups()}</div>
		<div class="chips">
			{#each groups as g (g.id)}
				{@render chip(g.id, g.name, picked.includes(g.id), () => (match = toggleTarget(match, g.id, g.kind)))}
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
	.nm {
		display: block;
		max-width: 14rem;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
</style>
