<script lang="ts">
	import type { UserRow } from '@bindings/UserRow';
	import { Icon, Menu, type MenuItem } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let {
		users,
		selected = $bindable()
	}: {
		users: readonly UserRow[];
		/** User ids; empty is everyone. */
		selected: string[];
	} = $props();

	const current = $derived.by(() => {
		if (selected.length === 0) return m.home_users_filter_all();
		if (selected.length > 1) return m.home_users_filter_count({ count: selected.length });
		return users.find((u) => u.id === selected[0])?.name ?? m.home_users_filter_count({ count: 1 });
	});
	const toggle = (id: string) => {
		selected = selected.includes(id) ? selected.filter((s) => s !== id) : [...selected, id].sort();
	};
	const items = $derived<MenuItem[]>([
		{
			id: 'all',
			label: m.home_users_filter_all(),
			pressed: selected.length === 0,
			onselect: () => (selected = [])
		},
		...users.map((u) => ({
			id: u.id,
			label: u.name,
			pressed: selected.includes(u.id),
			keepOpen: true,
			onselect: () => toggle(u.id)
		}))
	]);
</script>

<Menu
	label={`${m.home_users_filter_label()}: ${current}`}
	{items}
	variant="default"
	size="sm"
	placement="bottom-end"
	panelStyle="max-height: min(24rem, 70vh); overflow-y: auto"
	data-journey="users-filter"
>
	{#snippet trigger()}
		<span>{current}</span>
		<Icon name="chevron-down" size={16} />
	{/snippet}
</Menu>
