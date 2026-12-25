<script lang="ts">
	import { Button, IconButton } from '@dorsk/tsumikit';
	import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import LiveVoiceWave from './LiveVoiceWave.svelte';
	import { liveLabel } from './liveLabel';

	let { voice }: { voice: LiveVoice } = $props();

	/** A press here leaves the focus, and a phone's keyboard, in the message. */
	const keepFocus = (e: MouseEvent) => e.preventDefault();
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div
	class="live-bar"
	onmousedown={keepFocus}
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
	<Button
		aria-label={voice.muted ? m.voice_live_unmute() : m.voice_live_mute()}
		title={voice.muted ? m.voice_live_unmute() : m.voice_live_mute()}
		onclick={() => voice.toggleMute()}
	>
		{voice.muted ? m.composer_voice_unmute() : m.composer_voice_mute()}
	</Button>
</div>

<style>
	.live-bar {
		display: flex;
		align-items: center;
		justify-content: flex-end;
		gap: var(--sp-2);
		min-width: 0;
		/* As high with its buttons as without: they come and go with the status. */
		min-height: max(var(--box-md), var(--control-height-default));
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
