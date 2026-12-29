<script lang="ts">
	let { sessionId }: { sessionId: string; id?: string } = $props();
</script>

<p data-testid="events-stub">{sessionId}</p>
