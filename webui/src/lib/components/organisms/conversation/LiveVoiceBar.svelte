<script lang="ts">
	import { IconButton } from '@dorsk/tsumikit';
	import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import LiveVoiceWave from './LiveVoiceWave.svelte';
	import { liveLabel } from './liveLabel';

	let { voice }: { voice: LiveVoice } = $props();
</script>

<div
	class="live-bar"
	data-journey="voice-live"
	data-status={voice.status}
	role="status"
	aria-live="polite"
>
	{#if voice.error}
		<span class="status error" title={voice.error}>{voice.error}</span>
	{:else}
		<LiveVoiceWave {voice} />
		<span class="status">{liveLabel(voice)}</span>
	{/if}
	<span class="press">
		{#if voice.status === 'listening' && !voice.muted && voice.hearing && !voice.error}
			<IconButton
				icon="send"
				box="md"
				size={18}
				variant="ghost"
				label={m.voice_live_send_now()}
				title={m.voice_live_send_now()}
				onclick={() => voice.sendNow()}
			/>
		{/if}
		{#if voice.status === 'speaking'}
			<IconButton
				icon="pause"
				box="md"
				size={20}
				variant="ghost"
				label={m.voice_live_interrupt()}
				title={m.voice_live_interrupt()}
				onclick={() => voice.interrupt()}
			/>
		{/if}
	</span>
</div>

<style>
	.live-bar {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
		flex: 1;
		/* Over the button that opens the field: only its own buttons take a press. */
		position: relative;
		pointer-events: none;
	}
	.press {
		display: contents;
		pointer-events: auto;
	}
	.status {
		color: var(--text-muted);
		white-space: nowrap;
	}
	.error {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		color: var(--danger);
	}
</style>
