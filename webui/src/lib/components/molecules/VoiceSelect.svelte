<script lang="ts">
	// The voices the instance's speech service really has, below what speaks
	// when none is picked.
	import type { VoiceConfigInfo } from '@bindings/VoiceConfigInfo';
	import { Select } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { endpoints } from '#lib/queries/index.ts';
	import { voiceCaps } from '#lib/voice/capabilities.ts';

	let {
		config,
		value,
		none,
		label,
		size,
		variant,
		onpick
	}: {
		config: VoiceConfigInfo | undefined;
		value: string | undefined;
		/** The option that picks no voice. */
		none: string;
		label: string;
		size?: 'sm' | 'md';
		/** `ghost` covers the row it is in, which shows the value. */
		variant?: 'ghost';
		onpick: (voice: string) => void;
	} = $props();

	let voices = $state<string[]>([]);
	const model = $derived(voiceCaps(config).tts ? config?.tts_model : undefined);
	$effect(() => {
		if (!model) return;
		let current = true;
		endpoints
			.voiceVoices()
			.then((v) => current && (voices = v.voices))
			.catch(() => {});
		return () => {
			current = false;
		};
	});

	/** A saved voice the model lacks, which the server swaps for the instance voice. */
	const unavailable = $derived(value && voices.length && !voices.includes(value) ? value : null);
	const choices = $derived(value && !voices.includes(value) ? [value, ...voices] : voices);
	/** The voice the server speaks instead: the instance voice if the model lists it, else its first. */
	const fallback = $derived.by(() => {
		const instance = config?.tts_voice ?? '';
		return voices.length && !voices.includes(instance) ? voices[0] : instance;
	});
	const text = (v: string) =>
		v === unavailable
			? m.settings_voice_voice_unavailable({ voice: v, model: model ?? '', fallback })
			: v;
</script>

<Select
	value={value ?? ''}
	style="width:100%"
	{size}
	{variant}
	aria-label={label}
	onchange={(e: Event) => onpick((e.currentTarget as HTMLSelectElement).value)}
>
	<option value="">{none}</option>
	{#each choices as v, i (i)}
		<option value={v}>{text(v)}</option>
	{/each}
</Select>
