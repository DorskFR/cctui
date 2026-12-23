<script lang="ts">
	import ListBoundary from './ListBoundary.svelte';
	let { ids }: { ids: string[] } = $props();
</script>

<p>beside</p>
<ListBoundary name="test list" retryMs={100}>
	{#each ids as id (id)}<i>{id}</i>{/each}
</ListBoundary>
