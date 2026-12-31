<script lang="ts">
	import { Badge, Icon, type IconName, Menu, type MenuItem } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { offeredSections, STARTED_BY, type Section, type StartedBy } from '../../../routes/sessions/sessions.logic';

	// One square toolbar button that opens a menu of INDEPENDENT on/off section
	// toggles — any combination can be shown at once, so every item is `keepOpen`.
	// `sections` is bindable so the parent owns persistence; toggling mutates it
	// here (never to empty).
	let {
		sections = $bindable(),
		startedBy = $bindable('all')
	}: { sections: Set<Section>; startedBy?: StartedBy } = $props();

	const STARTED: Record<StartedBy, () => string> = {
		all: m.sessions_started_all,
		mine: m.sessions_started_mine,
		scheduled: m.sessions_started_scheduled
	};

	const STARTED_ICON: Record<StartedBy, IconName> = { all: 'users', mine: 'user', scheduled: 'clock' };

	const options = $derived(offeredSections(hasFeature));
	const count = $derived(options.filter((o) => sections.has(o.value)).length);
	const filtering = $derived(count < options.length || startedBy !== 'all');

	function toggle(v: Section) {
		const next = new Set(sections);
		if (next.has(v)) next.delete(v);
		else next.add(v);
		if (!options.some((o) => next.has(o.value))) return; // keep at least one on
		sections = next;
	}

	const items = $derived<MenuItem[]>([
		...options.map((sec) => ({
			label: sec.label,
			icon: sec.icon,
			pressed: sections.has(sec.value),
			keepOpen: true,
			onselect: () => toggle(sec.value),
			attrs: { 'data-journey': 'option', 'data-journey-key': sec.value }
		})),
		...(hasFeature('automation')
			? STARTED_BY.map((by) => ({
					label: STARTED[by](),
					icon: STARTED_ICON[by],
					pressed: startedBy === by,
					keepOpen: true,
					onselect: () => (startedBy = by),
					attrs: { 'data-started-by': by }
				}))
			: [])
	]);
</script>

<div class="section-filter" data-journey="sections">
	<Menu
		label={m.sessions_filter_sections()}
		{items}
		placement="bottom-end"
		title={[
			m.sessions_filter_sections_count({ count, total: options.length }),
			startedBy === 'all' ? '' : STARTED[startedBy]()
		]
			.filter(Boolean)
			.join(' · ')}
	>
		{#snippet trigger()}
			<Icon name="filter" size={18} />
		{/snippet}
	</Menu>
	{#if filtering}
		<span class="count" aria-hidden="true">
			<Badge size="xs" numeric tone="accent" variant="solid">{count}</Badge>
		</span>
	{/if}
</div>

<style>
	.section-filter {
		position: relative;
		display: inline-flex;
		align-items: center;
		flex: none;
	}
	/* Shown when not all sections are enabled (a filter is active). `Menu` has no
	   trigger count prop, so the pill is positioned over the trigger here. */
	.count {
		position: absolute;
		top: -0.35rem;
		right: -0.35rem;
		pointer-events: none;
	}
</style>
