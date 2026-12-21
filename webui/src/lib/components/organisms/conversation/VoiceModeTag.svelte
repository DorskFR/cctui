<script lang="ts">
	import { Icon } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let { mode }: { mode: 'voice' | 'dictation' } = $props();

	const label = $derived(mode === 'voice' ? m.composer_voice_mode_voice() : m.composer_voice_mode_dictation());
</script>

<span class="mode" data-mode={mode} title={label}>
	<Icon name={mode === 'voice' ? 'audio-lines' : 'mic'} size={16} />
	<span class="word">{label}</span>
</span>

<style>
	.mode {
		flex: none;
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1);
		color: var(--text-muted);
		white-space: nowrap;
	}
	/* A phone-width bar keeps the icon only, so the waveform keeps its room. */
	@container voice-bar (max-width: 24rem) {
		.word {
			position: absolute;
			width: 1px;
			height: 1px;
			overflow: hidden;
			clip-path: inset(50%);
		}
	}
</style>
