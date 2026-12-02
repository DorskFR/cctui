<script lang="ts">
	import { IconButton } from '@dorsk/tsumikit';
	import { WAVE_BARS, type DictationSession } from '#lib/voice/dictationSession.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let { dictation }: { dictation: DictationSession } = $props();

	const DELAYS = Array.from({ length: WAVE_BARS }, (_, i) => ((i * 7) % 10) / 10);
	const transcribing = $derived(dictation.phase === 'transcribing');
	const metered = $derived(dictation.levels.length > 0);
	const heights = $derived(
		Array.from({ length: WAVE_BARS }, (_, i) => dictation.levels[i - (WAVE_BARS - dictation.levels.length)] ?? 0)
	);
</script>

<div
	class="dictation-bar"
	data-journey="voice-recording"
	data-phase={dictation.phase}
	role="status"
	aria-live="polite"
>
	<IconButton
		icon="x"
		box="md"
		size={20}
		variant="ghost"
		disabled={transcribing}
		label={m.voice_dictate_discard()}
		title={m.voice_dictate_discard()}
		onclick={() => dictation.cancel()}
	/>
	{#if transcribing}
		<span class="transcribing">{m.composer_voice_transcribing()}</span>
	{:else}
		<span class="wave" class:metered aria-hidden="true">
			{#if metered}
				{#each heights as h, i (i)}<i style:transform="scaleY({Math.max(0.08, h)})"></i>{/each}
			{:else}
				{#each DELAYS as delay, i (i)}<i style:animation-delay="-{delay}s"></i>{/each}
			{/if}
		</span>
		<span class="timer" aria-label={m.voice_dictate_recording()}>{dictation.timer}</span>
	{/if}
	<IconButton
		icon="check"
		box="md"
		size={20}
		pill
		variant="primary"
		disabled={transcribing}
		label={m.voice_dictate_stop()}
		title={m.voice_dictate_stop()}
		onclick={() => dictation.toggle()}
	/>
</div>

<style>
	.dictation-bar {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
		flex: 1;
	}
	.wave {
		flex: 1;
		display: flex;
		align-items: center;
		justify-content: center;
		gap: 3px;
		height: 1.5rem;
		min-width: 0;
		overflow: hidden;
		color: var(--danger);
	}
	.wave i {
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
	.timer {
		font-variant-numeric: tabular-nums;
		color: var(--text-muted);
		min-width: 3ch;
	}
	.transcribing {
		flex: 1;
		text-align: center;
		color: transparent;
		background: linear-gradient(
				90deg,
				var(--text-muted) 0%,
				var(--text) 50%,
				var(--text-muted) 100%
			)
			0 0 / 200% 100%;
		background-clip: text;
		animation: shimmer 1.4s linear infinite;
	}
	@keyframes level {
		from {
			transform: scaleY(0.2);
		}
		to {
			transform: scaleY(1);
		}
	}
	@keyframes shimmer {
		to {
			background-position: -200% 0;
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.wave i,
		.transcribing {
			animation: none;
		}
		.wave i {
			transform: scaleY(0.5);
		}
		.transcribing {
			color: var(--text-muted);
		}
	}
</style>
