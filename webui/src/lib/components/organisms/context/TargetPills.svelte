<script lang="ts">
	import type { ContextMatch } from '@bindings/ContextMatch';
	import { m } from '#lib/paraglide/messages.js';
	import { fishPath } from '#lib/format.ts';
	import { isBuiltin, targetsOf } from './coverage.logic';
	import Pill from './Pill.svelte';

	let {
		match,
		isGroup,
		name,
		labelName,
		why = null,
		wrap = false
	}: {
		match: ContextMatch;
		isGroup: (id: string) => boolean;
		name: (id: string) => string;
		labelName: (id: string) => string;
		/** The target that makes the entry apply to the selected one. */
		why?: string | null;
		wrap?: boolean;
	} = $props();

	const narrowing = $derived([
		...match.paths.map((p) => ({ cond: p, text: fishPath(p) })),
		...[
			...match.labels.map(labelName),
			...match.adapters,
			...(match.dispatch ? [m.context_page_only_dispatch()] : []),
			...(match.dispatchers ?? []),
			...(match.profiles ?? [])
		].map((cond) => ({ cond, text: cond }))
	]);
	const kind = (id: string) => (isBuiltin(id) ? 'builtin' : isGroup(id) ? 'group' : 'machine');
</script>

<span class="pills" class:wrap data-pills>
	{#each targetsOf(match) as id (id)}
		<Pill kind={kind(id)} why={why === id} title={name(id)}>{name(id)}</Pill>
	{/each}
	{#each narrowing as { cond, text }, i (i)}
		<Pill kind="when" title={m.context_page_only_when({ cond })}>{text}</Pill>
	{/each}
</span>

<style>
	.pills {
		display: flex;
		align-items: center;
		gap: var(--sp-1);
		min-width: 0;
		overflow: hidden;
	}
	.pills.wrap {
		flex-wrap: wrap;
	}
</style>
