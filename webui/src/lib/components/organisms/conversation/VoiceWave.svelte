<script lang="ts">
	import { WAVE_BARS } from '#lib/voice/dictationSession.svelte.ts';

	let {
		levels,
		color = 'var(--danger)',
		dim = false,
		snug = false
	}: { levels: number[]; color?: string; dim?: boolean; snug?: boolean } = $props();

	const DELAYS = Array.from({ length: WAVE_BARS }, (_, i) => ((i * 7) % 10) / 10);
	const metered = $derived(levels.length > 0);
	/** One path for all bars: a transform on each made the browser rebuild its layers
	 *  with every beat. */
	const bars = $derived(
		Array.from({ length: WAVE_BARS }, (_, i) => {
			const reach = Math.max(0.01, (levels[i - (WAVE_BARS - levels.length)] ?? 0) * 12 - 1.5);
			return `M${i * 6 + 1.5} ${12 - reach}V${12 + reach}`;
		}).join('')
	);
</script>

<span class="wave" class:metered class:dim class:snug aria-hidden="true" style:color>
	{#if metered}
		<svg width={WAVE_BARS * 6 - 3} height="24"><path d={bars} /></svg>
	{:else}
		{#each DELAYS as delay, i (i)}
			<i style:animation-delay="-{delay}s"></i>
		{/each}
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
	.wave.snug {
		flex: 0 1 auto;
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
	svg {
		flex: none;
		margin-inline: auto;
		stroke: currentColor;
		stroke-width: 3;
		stroke-linecap: round;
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
