<script lang="ts">
	import { IconButton } from '@dorsk/tsumikit';
	import type { DictationSession } from '#lib/voice/dictationSession.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let { dictation, disabled = false }: { dictation: DictationSession; disabled?: boolean } = $props();
</script>

<span class="voice-controls" data-journey="voice-controls">
	<IconButton
		icon="mic"
		box="md"
		size={20}
		variant="ghost"
		pressed={dictation.phase === 'recording'}
		loading={dictation.phase === 'transcribing'}
		{disabled}
		label={m.voice_dictate_hint()}
		title={m.voice_dictate_hint()}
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
