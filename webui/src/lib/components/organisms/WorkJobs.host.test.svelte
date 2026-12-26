<script lang="ts">
	import { QueryClientProvider, type QueryClient } from '@tanstack/svelte-query';
	import NotificationBell from './NotificationBell.svelte';
	import WorkJobs from './WorkJobs.svelte';

	let { client }: { client: QueryClient } = $props();
</script>

<QueryClientProvider {client}>
	<WorkJobs>
		{#snippet children(jobs)}<NotificationBell {jobs} />{/snippet}
	</WorkJobs>
</QueryClientProvider>
