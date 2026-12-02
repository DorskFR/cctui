<script lang="ts">
	import { IconButton } from '@dorsk/tsumikit';
	import type { DictationSession } from '#lib/voice/dictationSession.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		dictation,
		disabled = false,
		live = false
	}: { dictation: DictationSession; disabled?: boolean; live?: boolean } = $props();

	const switching = $derived(dictation.switchesToLive);
	const label = $derived(
		switching ? m.composer_voice_switch_live() : live ? m.composer_voice_dictate_live_hint() : m.voice_dictate_hint()
	);
</script>

<span class="voice-controls" data-journey="voice-controls">
	<IconButton
		icon={switching ? 'audio-lines' : 'mic'}
		box="md"
		size={20}
		variant="ghost"
		pressed={dictation.phase === 'recording' && !switching}
		loading={dictation.phase === 'transcribing'}
		{disabled}
		{label}
		title={label}
		data-mode={switching ? 'live' : 'dictate'}
		style="touch-action: none; user-select: none; -webkit-touch-callout: none;"
		oncontextmenu={(e: MouseEvent) => e.preventDefault()}
		onpointerdown={(e: PointerEvent) => dictation.press(e)}
		onkeydown={(e: KeyboardEvent) => dictation.key(e)}
	/>
</span>

<style>
	.voice-controls {
		display: inline-flex;
		align-items: center;
	}
</style>
