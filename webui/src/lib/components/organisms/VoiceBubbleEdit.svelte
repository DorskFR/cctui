<script lang="ts">
	// In a bubble's menu: what the session is called by, and the voice and
	// speed it speaks with. All count at once, also while live voice runs.
	import { useQueryClient } from '@tanstack/svelte-query';
	import { Input } from '@dorsk/tsumikit';
	import { onDestroy } from 'svelte';
	import SpeedSelect from '#lib/components/molecules/SpeedSelect.svelte';
	import VoiceSelect from '#lib/components/molecules/VoiceSelect.svelte';
	import { m } from '#lib/paraglide/messages.js';
	import { useVoiceConfig } from '#lib/queries/index.ts';
	import { settings, type VoiceCall } from '#lib/settings.svelte.ts';
	import { voiceCaps } from '#lib/voice/capabilities.ts';
	import { saveVoice } from '#lib/voice/saveVoice.ts';
	import { sessionVoices } from '#lib/voice/sessionVoices.svelte.ts';
	import { blocks, nameHint, nameIssue } from '#lib/voice/voiceName.ts';

	let { call, dropped }: { call: VoiceCall; /** Escape closed the menu. */ dropped: () => boolean } = $props();

	const qc = useQueryClient();
	const config = useVoiceConfig();
	// svelte-ignore state_referenced_locally
	const { id } = call;
	// svelte-ignore state_referenced_locally
	let name = $state(call.name);
	const others = $derived(settings.voice.sessions.filter((s) => s.id !== id).map((s) => s.name));
	const issue = $derived(name.trim() === call.name ? null : nameIssue(name, others));
	const own = $derived(sessionVoices.own(id));
	const speed = $derived(sessionVoices.override(id)?.speed ?? null);
	const account = $derived(settings.voice.voice || config.data?.tts_voice || '');

	function save() {
		const next = name.trim();
		const { sessions } = settings.voice;
		const now = sessions.find((s) => s.id === id);
		if (!now || now.name === next || blocks(nameIssue(next, others))) return;
		settings.setVoice({ sessions: sessions.map((s) => (s.id === id ? { ...s, name: next } : s)) });
	}
	// A tap beside the menu takes the field away without a blur.
	onDestroy(() => {
		if (!dropped()) save();
	});
</script>

<div class="edit">
	<Input
		size="sm"
		bind:value={name}
		aria-label={m.voice_bubble_rename()}
		title={m.voice_bubble_rename()}
		autocomplete="off"
		autocapitalize="words"
		maxlength={24}
		invalid={blocks(issue)}
		onenter={save}
	/>
	{#if issue}<p role="status" class:bad={blocks(issue)}>{nameHint(issue, name)}</p>{/if}
	{#if voiceCaps(config.data).tts}
		<VoiceSelect
			config={config.data}
			value={own}
			none={account ? m.voice_menu_default({ value: account }) : m.voice_menu_default_unnamed()}
			label={m.settings_voice_voice_label()}
			size="sm"
			onpick={(voice) => void saveVoice(qc, id, { voice: voice || null, speed })}
		/>
		<SpeedSelect
			value={speed}
			none={m.voice_menu_default({ value: `${settings.voice.speed}×` })}
			label={m.voice_menu_speed()}
			size="sm"
			onpick={(speed) => void saveVoice(qc, id, { voice: own ?? null, speed })}
		/>
	{/if}
</div>

<style>
	.edit {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		min-width: 12rem;
		padding: var(--sp-2) var(--sp-3);
		border-bottom: 1px solid var(--border);
	}
	p {
		margin: 0;
		font-size: var(--fs-xs);
		color: var(--warn);
	}
	p.bad {
		color: var(--danger);
	}
</style>
