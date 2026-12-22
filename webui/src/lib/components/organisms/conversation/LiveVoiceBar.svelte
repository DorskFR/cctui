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
	<LiveVoiceWave {voice} />
	{#if voice.error}
		<span class="status error" title={voice.error}>{voice.error}</span>
	{:else}
		<span class="status">{liveLabel(voice)}</span>
	{/if}
	{#if voice.status === 'listening' && !voice.muted}
		<IconButton
			icon="send"
			box="md"
			size={18}
			variant="ghost"
			label={m.voice_live_send_now()}
			title={m.voice_live_send_now()}
			disabled={!voice.hearing}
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
</div>

<style>
	.live-bar {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
		flex: 1;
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
