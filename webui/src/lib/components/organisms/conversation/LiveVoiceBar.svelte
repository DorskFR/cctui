<script lang="ts">
	import { Button, IconButton, Text } from '@dorsk/tsumikit';
	import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		voice,
		onstop,
		landed = false
	}: { voice: LiveVoice; onstop: () => void; landed?: boolean } = $props();

	const label = $derived.by(() => {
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
	const swell = $derived(voice.muted ? 0 : Math.min(1, voice.level * 4));
</script>

<div class="live-voice" class:muted={voice.muted} data-journey="voice-live" data-status={voice.status}>
	{#if voice.transcript && !landed}
		<div class="transcript"><Text size="sm" tone="muted" truncate>{voice.transcript}</Text></div>
	{/if}
	<div class="live-bar" role="status">
		<span
			class="orb"
			aria-label={m.voice_live_level()}
			role="img"
			style:--orb={color}
			style:--swell={swell}
		></span>
		<span class="status">{label}</span>
		<span class="tools">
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
			<IconButton
				icon={voice.muted ? 'mic-off' : 'mic'}
				box="md"
				size={20}
				variant="ghost"
				pressed={voice.muted}
				label={voice.muted ? m.voice_live_unmute() : m.voice_live_mute()}
				title={voice.muted ? m.voice_live_unmute() : m.voice_live_mute()}
				onclick={() => voice.toggleMute()}
			/>
		</span>
		<Button variant="danger" pill title={m.voice_live_stop()} onclick={onstop}>
			{m.composer_voice_end()}
		</Button>
	</div>
</div>

<style>
	.live-voice {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		padding: var(--sp-2) var(--sp-3) calc(var(--sp-2) + var(--safe-bottom, 0px));
		border-top: 1px solid var(--border);
		background: var(--bg-elevated);
	}
	.transcript {
		min-width: 0;
		padding-inline: var(--sp-1);
	}
	.live-bar {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
	}
	.orb {
		flex: 0 0 auto;
		width: 1.75rem;
		height: 1.75rem;
		margin-inline: var(--sp-1);
		border-radius: 50%;
		background: radial-gradient(circle at 35% 35%, color-mix(in srgb, var(--orb) 55%, white), var(--orb));
		box-shadow: 0 0 calc(4px + var(--swell) * 14px) color-mix(in srgb, var(--orb) 70%, transparent);
		scale: calc(0.85 + var(--swell) * 0.3);
		transition:
			scale 80ms linear,
			box-shadow 80ms linear;
	}
	.status {
		flex: 1;
		min-width: 0;
		font-weight: var(--fw-medium);
	}
	.tools {
		display: inline-flex;
		align-items: center;
	}
	.live-voice.muted .orb {
		opacity: 0.4;
	}
	@media (prefers-reduced-motion: reduce) {
		.orb {
			transition: none;
		}
	}
</style>
