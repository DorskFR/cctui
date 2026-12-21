<script lang="ts">
	import { IconButton } from '@dorsk/tsumikit';
	import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
	import { WAVE_BARS, barHeight } from '#lib/voice/dictationSession.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import VoiceModeTag from './VoiceModeTag.svelte';
	import VoiceWave from './VoiceWave.svelte';

	let { voice, onstop }: { voice: LiveVoice; onstop: () => void } = $props();

	const TICK_MS = 80;
	/** `LiveVoice.level` is the frame RMS times this. */
	const LEVEL_GAIN = 4;

	const label = $derived.by(() => {
		if (voice.muted && voice.status === 'listening') return m.composer_voice_muted();
		switch (voice.status) {
			case 'warming':
				return m.voice_live_warming();
			case 'listening':
				return m.voice_live_listening();
			case 'thinking':
				return m.voice_live_thinking();
			case 'speaking':
				return m.voice_live_speaking();
			default:
				return m.voice_live_connecting();
		}
	});
	const color = $derived(
		voice.status === 'speaking'
			? 'var(--role-assistant)'
			: voice.status === 'thinking' || voice.status === 'warming'
				? 'var(--warn)'
				: 'var(--ok)'
	);

	let levels = $state<number[]>([]);
	$effect(() => {
		const ticker = setInterval(() => {
			const height = voice.muted ? 0 : barHeight(voice.level / LEVEL_GAIN);
			levels = [...levels, height].slice(-WAVE_BARS);
		}, TICK_MS);
		return () => clearInterval(ticker);
	});
</script>

<div
	class="live-bar"
	data-journey="voice-live"
	data-status={voice.status}
	role="status"
	aria-live="polite"
>
	<IconButton
		icon="x"
		box="md"
		size={20}
		variant="ghost"
		label={m.voice_live_stop()}
		title={m.voice_live_stop()}
		onclick={onstop}
	/>
	<VoiceModeTag mode="voice" />
	<VoiceWave {levels} {color} dim={voice.muted} />
	{#if voice.error}
		<span class="status error" title={voice.error}>{voice.error}</span>
	{:else}
		<span class="status">{label}</span>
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
		container: voice-bar / inline-size;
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
