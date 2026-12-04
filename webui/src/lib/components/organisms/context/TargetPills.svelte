<script lang="ts">
	import { Badge } from '@dorsk/tsumikit';
	import type { ContextMatch } from '@bindings/ContextMatch';
	import { m } from '#lib/paraglide/messages.js';
	import { isBuiltin, targetsOf } from './coverage.logic';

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
		...match.paths,
		...match.labels.map(labelName),
		...match.adapters,
		...(match.dispatch ? [m.context_page_only_dispatch()] : []),
		...(match.dispatchers ?? []),
		...(match.profiles ?? [])
	]);
	const tone = (id: string) => (isBuiltin(id) ? 'neutral' : isGroup(id) ? 'violet' : 'info');
</script>

<span class="pills" class:wrap data-pills>
	{#each targetsOf(match) as id (id)}
		<Badge size="xs" truncate tone={tone(id)} active={why === id} border={why === id} title={name(id)} data-why={why === id ? '' : undefined}
			>{name(id)}</Badge
		>
	{/each}
	{#each narrowing as cond, i (i)}
		<Badge size="xs" truncate variant="text" border mono title={m.context_page_only_when({ cond })}>{cond}</Badge>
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
