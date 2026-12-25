<script lang="ts">
	import type { Snippet } from 'svelte';
	import { IconButton, SectionHeader } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import SessionSortMenu from './SessionSortMenu.svelte';

	type SortField = 'activity' | 'created' | 'name';
	type SortDir = 'asc' | 'desc';

	let {
		label,
		title,
		count,
		hue,
		lead,
		sort,
		sortDir,
		onsort,
		hidden,
		ontogglehidden,
		onarchive,
		archiving = false,
		note
	}: {
		label: string;
		// Rendered title; empty when `lead` already names the section.
		title?: string;
		count: number;
		hue?: number;
		lead?: Snippet;
		sort: SortField;
		sortDir: SortDir;
		onsort: (field: SortField) => void;
		hidden: boolean;
		ontogglehidden: () => void;
		onarchive?: () => void;
		archiving?: boolean;
		/** Something to see to in this section, before its controls. */
		note?: Snippet;
	} = $props();

	const eyeLabel = $derived(
		hidden ? m.sessions_section_show({ section: label }) : m.sessions_section_hide({ section: label })
	);
	const archiveLabel = $derived(m.sessions_archive_section({ section: label }));
	const heading = $derived(title ?? label);
	let el = $state<HTMLElement>();
	let width = $state(Infinity);
	let height = $state(0);
	// A narrow row drops the sort words and shows a bare count.
	// In em, so the text-size control moves the step with the text; a size
	// change shows up as a new height.
	const tight = $derived.by(() => {
		void height;
		if (!el) return false;
		return width < 27.75 * parseFloat(getComputedStyle(el).fontSize);
	});
	const countLabel = $derived(tight ? String(count) : m.sessions_group_count({ count }));
</script>

<div class="ssh" bind:this={el} bind:clientWidth={width} bind:clientHeight={height}>
	<SectionHeader
		variant="group"
		level={3}
		size="sm"
		title={heading}
		{hue}
		count={countLabel}
		{lead}
		actions={headerActions}
	/>
</div>

{#snippet headerActions()}
	{@render note?.()}
	<SessionSortMenu {sort} {sortDir} {onsort} compact={tight} journey="group-sort" />
	<IconButton
		inline
		data-journey="group-hide"
		icon={hidden ? 'eye' : 'eye-off'}
		size={14}
		label={eyeLabel}
		title={eyeLabel}
		onclick={ontogglehidden}
	/>
	{#if onarchive}
		<IconButton
			inline
			data-journey="group-archive"
			icon="archive"
			size={14}
			label={archiveLabel}
			title={archiveLabel}
			disabled={archiving || count === 0}
			data-testid="archive-section"
			onclick={onarchive}
		/>
	{/if}
{/snippet}
