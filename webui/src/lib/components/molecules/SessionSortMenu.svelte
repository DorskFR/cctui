<script lang="ts">
	import { Icon, Menu, Text, type IconName, type MenuItem } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	type SortField = 'activity' | 'created' | 'name';
	type SortDir = 'asc' | 'desc';

	let {
		sort,
		sortDir,
		onsort,
		words = (field) => m.sessions_sort_menu({ sort: field }),
		label = m.sessions_sort_menu_label(),
		compact = false,
		journey
	}: {
		sort: SortField;
		sortDir: SortDir;
		onsort: (field: SortField) => void;
		words?: (fieldLabel: string) => string;
		label?: string;
		compact?: boolean;
		journey?: string;
	} = $props();

	const FIELDS: SortField[] = ['activity', 'created', 'name'];
	const fieldLabel = (f: SortField): string =>
		f === 'created'
			? m.settings_sort_created()
			: f === 'name'
				? m.settings_sort_name()
				: m.settings_sort_activity();
	const dirIcon = $derived<IconName>(sortDir === 'asc' ? 'arrow-up' : 'arrow-down');
	const dirLabel = $derived(sortDir === 'asc' ? m.sessions_sort_asc() : m.sessions_sort_desc());
	const items = $derived<MenuItem[]>(
		FIELDS.map((f) => ({
			label: fieldLabel(f),
			pressed: f === sort,
			icon: f === sort ? dirIcon : undefined,
			onselect: () => onsort(f)
		}))
	);
</script>

<Menu {label} {items} bare placement="bottom-end">
	{#snippet trigger()}
		<Text
			data-journey={journey}
			size="xs"
			tone="faint"
			style="white-space:nowrap; display:inline-flex; align-items:center; gap: var(--sp-1)"
			>{#if !compact}<span>{words(fieldLabel(sort))}</span>{/if}<Icon
				name={dirIcon}
				label={dirLabel}
			/></Text
		>
	{/snippet}
</Menu>
