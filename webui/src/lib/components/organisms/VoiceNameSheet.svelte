<script lang="ts">
	// Asked once, when a session is taken into voice: the short name it is called
	// by, its colour, its voice and its speed.
	import { useQueryClient } from '@tanstack/svelte-query';
	import { Button, Field, IconButton, Input, Modal, Swatch, Text } from '@dorsk/tsumikit';
	import SpeedSelect from '#lib/components/molecules/SpeedSelect.svelte';
	import VoiceSelect from '#lib/components/molecules/VoiceSelect.svelte';
	import { m } from '#lib/paraglide/messages.js';
	import { endpoints, useVoiceConfig } from '#lib/queries/index.ts';
	import { MAX_VOICE_CALLS, settings, VOICE_COLORS } from '#lib/settings.svelte.ts';
	import { voiceCaps } from '#lib/voice/capabilities.ts';
	import type { LiveSession } from '#lib/voice/liveSession.svelte.ts';
	import { saveVoice } from '#lib/voice/saveVoice.ts';
	import { sessionVoices } from '#lib/voice/sessionVoices.svelte.ts';
	import { speakText } from '#lib/voice/speakLine.ts';
	import { blocks, nameHint, nameIssue, proposeName, remembered } from '#lib/voice/voiceName.ts';

	let { session, id, title }: { session: LiveSession; id: string; title: string } = $props();

	const qc = useQueryClient();
	const config = useVoiceConfig();
	const others = settings.voice.sessions;
	const full = others.length >= MAX_VOICE_CALLS;
	const names = others.map((c) => c.name);
	// svelte-ignore state_referenced_locally
	const before = remembered(id, names);
	const free = VOICE_COLORS.findIndex((_, i) => !others.some((c) => c.color === i));
	// svelte-ignore state_referenced_locally
	let name = $state(before?.name ?? proposeName(title, names));
	let color = $state(before && !others.some((c) => c.color === before.color) ? before.color : Math.max(0, free));
	const saved = sessionVoices.resolve(id);
	let voice = $state(saved.voice ?? before?.voice ?? null);
	let speed = $state(saved.speed);
	let picked = $state(false);
	/** A voice taken only to sound different: nobody chose it. */
	let assigned = $state(false);
	const account = $derived(settings.voice.voice || config.data?.tts_voice || '');
	const byDefault = (value: string) =>
		value ? m.voice_menu_default({ value }) : m.voice_menu_default_unnamed();
	/** Where what the sheet opened with comes from. */
	const source = $derived.by(() => {
		if (picked) return null;
		if (assigned) return m.voice_name_told_apart();
		if (saved.from === 'folder') return m.voice_name_from_folder();
		return saved.from === 'session' || before?.voice ? m.voice_name_from_session() : null;
	});

	$effect(() => {
		if (!others.length) return;
		void endpoints
			.voiceVoices()
			.then((v) => {
				// Two sessions are told apart by ear, unless something was chosen.
				const inUse = others.map((c) => sessionVoices.voice(c.id) || account);
				const chosen = saved.from === 'session' || !!before?.voice;
				if (picked || chosen || (voice && !inUse.includes(voice))) return;
				const free = v.voices.find((x) => x !== account && !inUse.includes(x));
				if (free) [voice, assigned] = [free, true];
			})
			.catch(() => {});
	});

	const issue = $derived(nameIssue(name, names));
	const hint = $derived(nameHint(issue, name));

	const close = () => (session.naming = null);
	function start(e?: SubmitEvent) {
		e?.preventDefault();
		if (full || blocks(issue)) return;
		// Closing takes the props away.
		const [to, called] = [id, title];
		const call = { id: to, name: name.trim(), color };
		const next = { voice, speed };
		settings.setVoice({ sessions: [...settings.voice.sessions, call] });
		const changed = voice !== saved.voice || speed !== saved.speed;
		if (changed || saved.from === 'folder') void saveVoice(qc, to, next, picked || !assigned);
		close();
		session.start(to, called);
	}
	const hear = () =>
		void speakText(`voice-name:${voice}`, name.trim() || title, {
			voice: voice || settings.voice.voice,
			speed: speed ?? settings.voice.speed,
			speaker: settings.voice.speakerId
		}).catch(() => {});
</script>

<Modal title={m.voice_name_title()} onclose={close}>
	{#snippet body()}
		{#if full}
			<p>{m.voice_name_full({ n: MAX_VOICE_CALLS })}</p>
		{:else}
			<form id="voice-name" class="form" onsubmit={start}>
				<Field label={m.voice_name_label()}>
					<Input bind:value={name} autocomplete="off" autocapitalize="words" maxlength={24} data-autofocus />
				</Field>
				<p class="hint" class:warn={!!issue} role="status">{hint}</p>
				<div class="colors" role="group" aria-label={m.voice_name_color()}>
					{#each VOICE_COLORS as c, i (c)}
						<Swatch
							interactive
							size="lg"
							color={c}
							label={m.voice_name_color_n({ n: i + 1 })}
							selected={color === i}
							onclick={() => (color = i)}
						/>
					{/each}
				</div>
				{#if voiceCaps(config.data).tts}
					<div class="lines">
						<Text size="sm">{m.voice_name_voice()}</Text>
						<div class="voice">
							<VoiceSelect
								config={config.data}
								value={voice ?? undefined}
								none={byDefault(account)}
								label={m.voice_name_voice()}
								onpick={(v) => ((voice = v || null), (picked = true))}
							/>
							<IconButton icon="audio-lines" box="md" size={20} label={m.voice_name_hear()} title={m.voice_name_hear()} onclick={hear} />
						</div>
						<Text size="sm">{m.voice_menu_speed()}</Text>
						<SpeedSelect
							value={speed}
							none={byDefault(`${settings.voice.speed}×`)}
							label={m.voice_menu_speed()}
							onpick={(s) => ((speed = s), (picked = true))}
						/>
						{#if source}<p class="source">{source}</p>{/if}
					</div>
				{/if}
			</form>
		{/if}
	{/snippet}
	{#snippet footer()}
		<Button block onclick={close}>{m.common_cancel()}</Button>
		{#if !full}
			<Button block variant="primary" type="submit" form="voice-name" disabled={blocks(issue)}>{m.voice_name_start()}</Button>
		{/if}
	{/snippet}
</Modal>

<style>
	.form {
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
	}
	.hint {
		margin: 0;
		font-size: var(--fs-sm);
		color: var(--ok);
	}
	.hint.warn {
		color: var(--warn);
	}
	.colors {
		display: flex;
		gap: var(--sp-3);
	}
	.lines {
		display: grid;
		grid-template-columns: 6rem minmax(0, 1fr);
		align-items: center;
		gap: var(--sp-2);
	}
	.source {
		grid-column: 2;
		margin: 0;
		font-size: var(--fs-xs);
		color: var(--text-muted);
	}
	.voice {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
	}
</style>
