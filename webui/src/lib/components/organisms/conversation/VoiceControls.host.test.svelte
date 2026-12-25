<script lang="ts">
	import VoiceControls from './VoiceControls.svelte';
	import DictationBar from './DictationBar.svelte';
	import { DictationSession } from '#lib/voice/dictationSession.svelte.ts';

	let { ondictated }: { ondictated: (text: string, send: boolean) => void } = $props();

	const dictation = new DictationSession(
		(text, send) => ondictated(text, send)
	);
	$effect(() => () => dictation.cancel());
</script>

<VoiceControls {dictation} />
{#if dictation.active}<DictationBar {dictation} />{/if}
