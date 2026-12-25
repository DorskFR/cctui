<script lang="ts">
	import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import LiveVoiceWave from './LiveVoiceWave.svelte';
	import { liveLabel } from './liveLabel';

	let { voice, compact = false }: { voice: LiveVoice; compact?: boolean } = $props();

	/** The words that follow each other in a call: the widest of them sets the room. */
	const WORDS = [m.voice_live_listening, m.voice_live_thinking, m.voice_live_speaking, m.composer_voice_muted];
	const label = $derived(voice.error ?? liveLabel(voice));
	/** A longer text takes the room of the wave too, so the bar keeps its width. */
	const long = $derived(!!voice.error || !WORDS.some((word) => word() === label));
</script>

<span
	class="live-bar"
	class:compact
	class:long
	data-journey="voice-live"
	data-status={voice.status}
	role="status"
	aria-live="polite"
>
	{#if !long}<span class="meter"><LiveVoiceWave {voice} /></span>{/if}
	<span class="state">
		{#each WORDS as word (word)}<i data-word={word()} aria-hidden="true"></i>{/each}
		<span class="status" class:error={voice.error} title={label}>{label}</span>
	</span>
</span>

<style>
	.live-bar {
		--meter-w: 6rem;
		--meter-gap: var(--sp-2);
		flex: none;
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		padding-inline: var(--sp-2) var(--sp-1);
		font-size: var(--fs-sm);
	}
	.live-bar.compact {
		--meter-w: 1.125rem;
		--meter-gap: var(--sp-1);
		gap: var(--meter-gap);
		padding-inline: var(--sp-1) 0;
		font-size: var(--fs-xs);
	}
	.meter {
		flex: none;
		display: flex;
		width: var(--meter-w);
	}
	/* Every word lies in one cell, so another word moves nothing. */
	.state {
		display: grid;
		min-width: 0;
	}
	.state > * {
		grid-area: 1 / 1;
	}
	.state i::before {
		content: attr(data-word);
		visibility: hidden;
		font-style: normal;
		white-space: nowrap;
	}
	.long .state {
		padding-inline-start: calc(var(--meter-w) + var(--meter-gap));
	}
	.long .status {
		margin-inline-start: calc(-1 * (var(--meter-w) + var(--meter-gap)));
		min-width: calc(100% + var(--meter-w) + var(--meter-gap));
	}
	.status {
		/* The words alone set the width. */
		width: 0;
		min-width: 100%;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--text-muted);
	}
	.error {
		color: var(--danger);
	}
</style>
