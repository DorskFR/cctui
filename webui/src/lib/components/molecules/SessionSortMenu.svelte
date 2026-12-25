<script lang="ts">
	import { Button, Icon, Menu, Text, type IconName, type MenuItem } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { MENU_ROW, MENU_ROW_ICON } from './menuRow';

	type SortField = 'activity' | 'created' | 'name';
	type SortDir = 'asc' | 'desc';

	let {
		sort,
		sortDir,
		onsort,
		words = (field) => m.sessions_sort_menu({ sort: field }),
		label = m.sessions_sort_menu_label(),
		compact = false,
		toolbar = false,
		menu = false,
		journey
	}: {
		sort: SortField;
		sortDir: SortDir;
		onsort: (field: SortField) => void;
		words?: (fieldLabel: string) => string;
		label?: string;
		compact?: boolean;
		/** Icon-only trigger sized like the toolbar's other controls. */
		toolbar?: boolean;
		/** Rows for the overflow ⋯ menu instead of a trigger in the bar. */
		menu?: boolean;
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
	const current = $derived(`${words(fieldLabel(sort))} · ${dirLabel}`);
	const items = $derived<MenuItem[]>(
		FIELDS.map((f) => ({
			label: fieldLabel(f),
			pressed: f === sort,
			icon: f === sort ? dirIcon : undefined,
			onselect: () => onsort(f)
		}))
	);
</script>

{#if menu}
	<div class="group" role="group" aria-label={label} data-journey={journey}>
		<span class="caption"><Text size="xs" tone="faint">{label}</Text></span>
		{#each FIELDS as f (f)}
			<Button
				variant="ghost"
				size="sm"
				block
				style={MENU_ROW}
				role="menuitemcheckbox"
				aria-checked={f === sort}
				aria-label={fieldLabel(f)}
				title={f === sort ? `${fieldLabel(f)} · ${dirLabel}` : fieldLabel(f)}
				onclick={() => onsort(f)}
			>
				<span style={MENU_ROW_ICON}
					>{#if f === sort}<Icon name={dirIcon} size={16} />{/if}</span
				><span>{fieldLabel(f)}</span>
			</Button>
		{/each}
	</div>
{:else if toolbar}
	<Menu label={current} title={current} {items} placement="bottom-end" data-journey={journey}>
		{#snippet trigger()}
			<Icon label={dirLabel} size={18}>
				{#if sortDir === 'asc'}
					<path d="m3 8 4-4 4 4" />
					<path d="M7 4v16" />
					<path d="M11 12h4" />
					<path d="M11 16h7" />
					<path d="M11 20h10" />
				{:else}
					<path d="m3 16 4 4 4-4" />
					<path d="M7 20V4" />
					<path d="M11 4h10" />
					<path d="M11 8h7" />
					<path d="M11 12h4" />
				{/if}
			</Icon>
		{/snippet}
	</Menu>
{:else}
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
{/if}

<style>
	.group {
		display: flex;
		flex-direction: column;
		gap: 2px;
		padding-block: var(--sp-1);
	}
	.caption {
		padding-inline: var(--sp-2);
	}
</style>
