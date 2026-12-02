<script lang="ts">
	import PageHead from '#lib/components/molecules/PageHead.svelte';
	import EventFeed from './EventFeed.svelte';
	import EventFilterBar from './EventFilterBar.svelte';
	import { DEFAULT_FILTERS, type EventFilters } from '#lib/events.ts';
	import { useMe } from '#lib/queries/index.ts';
	import { m } from '#lib/paraglide/messages.js';

	let filters = $state<EventFilters>({ ...DEFAULT_FILTERS });
	const me = useMe();
	const admin = $derived(me.data?.scopes?.includes('admin') ?? false);
</script>

<div class="panel">
	<PageHead title={m.events_title()} info={m.events_subtitle()} />
	<EventFilterBar bind:filters {admin} />
	<EventFeed {filters} />
</div>

<style>
	.panel {
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
		min-width: 0;
	}
</style>
