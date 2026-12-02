<script lang="ts">
	import VoiceControls from './VoiceControls.svelte';
	import DictationBar from './DictationBar.svelte';
	import { DictationSession } from '#lib/voice/dictationSession.svelte.ts';

	let { ondictated, onlive }: { ondictated: (text: string) => void; onlive?: () => void } = $props();

	const dictation = new DictationSession(
		(text) => ondictated(text),
		() => false,
		() => onlive
	);
	$effect(() => () => dictation.cancel());
</script>

<VoiceControls {dictation} live={!!onlive} />
{#if dictation.active}<DictationBar {dictation} />{/if}
