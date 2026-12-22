<script lang="ts">
	import { Switch, Text } from '@dorsk/tsumikit';
	import { settings } from '#lib/settings.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
</script>

<label class="whisper" data-journey="voice-whisper" title={m.settings_voice_whisper_help()}>
	<Text size="sm" tone="muted">{m.voice_whisper_label()}</Text>
	<Switch
		bind:checked={() => settings.voice.whisper, (v) => settings.setVoice({ whisper: v })}
		label={m.voice_whisper_label()}
	/>
</label>

<style>
	.whisper {
		flex: none;
		display: inline-flex;
		align-items: center;
		gap: var(--sp-2);
		padding-inline: var(--sp-1);
		cursor: pointer;
		white-space: nowrap;
	}
	@media (pointer: coarse) {
		.whisper {
			min-height: 44px;
		}
	}
</style>
