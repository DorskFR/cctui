<script lang="ts">
	let { heading = true }: { heading?: boolean } = $props();
</script>

<div data-panel-stub data-heading={String(heading)}></div>
