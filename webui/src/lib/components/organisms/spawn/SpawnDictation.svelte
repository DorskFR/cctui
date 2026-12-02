<script lang="ts">
	import VoiceControls from '../conversation/VoiceControls.svelte';
	import DictationBar from '../conversation/DictationBar.svelte';
	import { useVoiceConfig } from '#lib/queries/index.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { voiceCaps } from '#lib/voice/capabilities.ts';
	import { DictationSession } from '#lib/voice/dictationSession.svelte.ts';
	import { dictateIntoPrompt, type DictationTarget } from './spawnDictation';

	let { sf }: { sf: DictationTarget & { busy: boolean } } = $props();

	const voiceConfig = useVoiceConfig();
	const caps = $derived(voiceCaps(voiceConfig.data));
	const dictation = new DictationSession(
		(text) => void dictateIntoPrompt(sf, text, settings.voice.autoSend),
		() => sf.busy
	);
	$effect(() => () => dictation.cancel());
</script>

{#if caps.stt}
	<div class="spawn-dictation" class:active={dictation.active} data-journey="spawn-dictation">
		{#if dictation.active}
			<DictationBar {dictation} />
		{:else}
			<VoiceControls {dictation} disabled={sf.busy} />
		{/if}
	</div>
{/if}

<style>
	.spawn-dictation {
		display: inline-flex;
		align-items: center;
	}
	.spawn-dictation.active {
		width: min(22rem, 70vw);
		padding-inline: var(--sp-1);
		border: 1px solid var(--accent);
		border-radius: var(--r-pill);
		background: var(--bg-elevated);
	}
</style>
