<script lang="ts">
	import VoiceControls from '../conversation/VoiceControls.svelte';
	import DictationBar from '../conversation/DictationBar.svelte';
	import { useVoiceConfig } from '#lib/queries/index.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { voiceCaps } from '#lib/voice/capabilities.ts';
	import { DictationSession } from '#lib/voice/dictationSession.svelte.ts';
	import { dictateIntoPrompt, type DictationTarget } from './spawnDictation';

	let {
		sf,
		active = $bindable(false)
	}: { sf: DictationTarget & { busy: boolean }; active?: boolean } = $props();

	const voiceConfig = useVoiceConfig();
	const caps = $derived(voiceCaps(voiceConfig.data));
	const dictation = new DictationSession(
		(text) => void dictateIntoPrompt(sf, text, settings.voice.autoSend),
		() => sf.busy
	);
	$effect(() => () => dictation.cancel());
	$effect(() => {
		active = dictation.active;
	});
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
		display: flex;
		width: 100%;
		overflow: hidden;
		box-shadow: 0 0 0 var(--sp-px) var(--accent);
		border-radius: var(--r-md);
		background: var(--bg-elevated);
	}
</style>
