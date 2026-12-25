<script lang="ts">
	import { asset } from '$app/paths';
	import sizes from '#lib/shots.json';

	let { name, alt }: { name: string; alt: string } = $props();

	const src = $derived(asset(`shots/${name}.webp` as Parameters<typeof asset>[0]));
	const shot = $derived((sizes as Record<string, { width: number; height: number; scale: number }>)[name]);
</script>

{#if shot}
	<a href={src} target="_blank" title="Open the picture in full size">
		<img
			{src}
			{alt}
			width={shot.width}
			height={shot.height}
			style:max-width="{Math.min(shot.width / shot.scale, 736)}px"
			loading="lazy"
		/>
	</a>
{/if}

<style>
	a {
		display: block;
	}
	img {
		display: block;
		width: 100%;
		height: auto;
		border: var(--edge-width) solid var(--surface-edge);
		border-radius: var(--r-md);
	}
</style>
