<script lang="ts">
	import { IconButton, Spinner } from '@dorsk/tsumikit';
	import type { DictationSession } from '#lib/voice/dictationSession.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import VoiceModeTag from './VoiceModeTag.svelte';
	import VoiceWave from './VoiceWave.svelte';

	let {
		dictation,
		confirm = true,
		showMode = false
	}: {
		dictation: DictationSession;
		/** False where the host ends the recording from its own Send. */
		confirm?: boolean;
		/** Name the mode where the host also offers voice mode. */
		showMode?: boolean;
	} = $props();

	const transcribing = $derived(dictation.phase === 'transcribing');
</script>

<div
	class="dictation-bar"
	data-journey="voice-recording"
	data-phase={dictation.phase}
	data-mic={dictation.mic}
	role="status"
	aria-live="polite"
>
	<IconButton
		icon="x"
		box="md"
		size={20}
		variant="ghost"
		label={m.voice_dictate_discard()}
		title={m.voice_dictate_discard()}
		onclick={() => dictation.cancel()}
	/>
	{#if showMode}
		<VoiceModeTag mode="dictation" />
	{/if}
	{#if transcribing}
		<span class="busy">
			<Spinner size={16} label="" />
			<span class="transcribing">{m.composer_voice_transcribing()}</span>
		</span>
	{:else}
		{#if dictation.mic === 'live'}
			<VoiceWave levels={dictation.levels} />
		{:else}
			<span class="mic-state" class:silent={dictation.mic === 'silent'}>
				{dictation.mic === 'silent' ? m.voice_dictate_no_audio() : m.voice_dictate_starting()}
			</span>
		{/if}
		<span class="timer" aria-label={m.voice_dictate_recording()}>{dictation.timer}</span>
	{/if}
	{#if confirm}
		<IconButton
			icon="check"
			box="md"
			size={20}
			variant={transcribing ? 'ghost' : 'primary'}
			disabled={transcribing}
			label={m.voice_dictate_stop()}
			title={m.voice_dictate_stop()}
			onclick={() => dictation.toggle()}
		/>
	{/if}
</div>

<style>
	.dictation-bar {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
		flex: 1;
		container: voice-bar / inline-size;
	}
	.timer {
		font-variant-numeric: tabular-nums;
		color: var(--text-muted);
		min-width: 3ch;
	}
	.mic-state {
		flex: 1;
		min-width: 0;
		text-align: center;
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
		color: var(--text-muted);
	}
	.mic-state.silent {
		color: var(--warn);
	}
	.busy {
		flex: 1;
		min-width: 0;
		display: flex;
		align-items: center;
		justify-content: center;
		gap: var(--sp-2);
		color: var(--text-muted);
	}
	.transcribing {
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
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
	@keyframes shimmer {
		to {
			background-position: -200% 0;
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.transcribing {
			animation: none;
			color: var(--text-muted);
		}
	}
</style>
