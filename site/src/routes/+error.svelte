<script lang="ts">
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { Heading, Link, PageShell, Text } from '@dorsk/tsumikit';
</script>

<svelte:head><title>{page.status} · cctui</title></svelte:head>

<PageShell>
	<Heading level={1}>{page.status}</Heading>
	<Text as="p">{page.error?.message} <Link href={resolve('/')} underline="always">Go to the start page</Link></Text>
</PageShell>
