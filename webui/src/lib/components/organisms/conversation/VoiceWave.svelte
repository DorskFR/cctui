<script lang="ts">
	import { WAVE_BARS } from '#lib/voice/dictationSession.svelte.ts';

	let {
		levels,
		color = 'var(--danger)',
		dim = false
	}: { levels: number[]; color?: string; dim?: boolean } = $props();

	const DELAYS = Array.from({ length: WAVE_BARS }, (_, i) => ((i * 7) % 10) / 10);
	const metered = $derived(levels.length > 0);
	const heights = $derived(
		Array.from({ length: WAVE_BARS }, (_, i) => levels[i - (WAVE_BARS - levels.length)] ?? 0)
	);
</script>

<span class="wave" class:metered class:dim aria-hidden="true" style:color>
	{#if metered}
		{#each heights as h, i (i)}<i style:transform="scaleY({Math.max(0.08, h)})"></i>{/each}
	{:else}
		{#each DELAYS as delay, i (i)}<i style:animation-delay="-{delay}s"></i>{/each}
	{/if}
</span>

<style>
	.wave {
		flex: 1;
		display: flex;
		align-items: center;
		justify-content: flex-end;
		gap: 3px;
		height: 1.5rem;
		min-width: 0;
		overflow: hidden;
		transition: color var(--dur-fast) ease;
	}
	.wave.dim {
		opacity: 0.4;
	}
	/* Centred while the bars fit; once they overflow, the oldest are clipped
	   on the left and the newest level stays in view. */
	.wave i:first-child {
		margin-inline-start: auto;
	}
	.wave i:last-child {
		margin-inline-end: auto;
	}
	.wave i {
		flex: none;
		width: 3px;
		height: 100%;
		border-radius: 2px;
		background: currentColor;
		transform-origin: center;
		animation: level 0.9s ease-in-out infinite alternate;
	}
	.wave.metered i {
		animation: none;
		transition: transform 60ms linear;
	}
	@keyframes level {
		from {
			transform: scaleY(0.2);
		}
		to {
			transform: scaleY(1);
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.wave i {
			animation: none;
			transform: scaleY(0.5);
		}
	}
</style>
