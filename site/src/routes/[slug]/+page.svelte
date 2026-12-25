<script lang="ts">
	import DocPage from '#lib/components/DocPage.svelte';

	let { data } = $props();
</script>

<DocPage doc={data.doc} next={data.next} />
