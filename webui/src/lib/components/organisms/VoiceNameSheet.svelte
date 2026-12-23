<script lang="ts">
	// Asked once, when a session is taken into voice: the short name it is called
	// by, its colour and its voice.
	import { Button, Field, IconButton, Input, Modal, Select, Swatch } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { endpoints } from '#lib/queries/index.ts';
	import { MAX_VOICE_CALLS, settings, VOICE_COLORS } from '#lib/settings.svelte.ts';
	import type { LiveSession } from '#lib/voice/liveSession.svelte.ts';
	import { speakText } from '#lib/voice/speakLine.ts';
	import { blocks, nameIssue, proposeName, remembered } from '#lib/voice/voiceName.ts';

	let { session, id, title }: { session: LiveSession; id: string; title: string } = $props();

	const others = settings.voice.sessions;
	const full = others.length >= MAX_VOICE_CALLS;
	const names = others.map((c) => c.name);
	// svelte-ignore state_referenced_locally
	const before = remembered(id, names);
	const free = VOICE_COLORS.findIndex((_, i) => !others.some((c) => c.color === i));
	// svelte-ignore state_referenced_locally
	let name = $state(before?.name ?? proposeName(title, names));
	let color = $state(before && !others.some((c) => c.color === before.color) ? before.color : Math.max(0, free));
	let voice = $state(before?.voice ?? '');
	let voices = $state<string[]>([]);

	$effect(() => {
		void endpoints
			.voiceVoices()
			.then((v) => {
				voices = v.voices;
				const taken = [settings.voice.voice, ...others.map((c) => c.voice)];
				if (others.length && !voice) voice = v.voices.find((x) => !taken.includes(x)) ?? '';
			})
			.catch(() => {});
	});

	const issue = $derived(nameIssue(name, names));
	const hint = $derived.by(() => {
		const said = { name: name.trim() };
		switch (issue) {
			case 'empty':
				return m.voice_name_empty();
			case 'command':
				return m.voice_name_command();
			case 'taken':
				return m.voice_name_taken();
			case 'similar':
				return m.voice_name_similar();
			case 'long':
				return m.voice_name_long();
			case 'opener':
				return m.voice_name_opener(said);
			default:
				return m.voice_name_ok(said);
		}
	});

	const close = () => (session.naming = null);
	function start(e?: SubmitEvent) {
		e?.preventDefault();
		if (full || blocks(issue)) return;
		// Closing takes the props away.
		const [to, called] = [id, title];
		const call = { id: to, name: name.trim(), color, ...(voice ? { voice } : {}) };
		settings.setVoice({ sessions: [...settings.voice.sessions, call] });
		close();
		session.start(to, called);
	}
	const hear = () =>
		void speakText(`voice-name:${voice}`, name.trim() || title, {
			voice: voice || settings.voice.voice,
			speed: settings.voice.speed,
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
				<div class="voice">
					<Select bind:value={voice} style="flex:1;min-width:0" aria-label={m.voice_name_voice()}>
						<option value="">{m.voice_name_voice_own()}</option>
						{#each voices as v (v)}<option value={v}>{v}</option>{/each}
					</Select>
					<IconButton icon="audio-lines" box="md" size={20} label={m.voice_name_hear()} title={m.voice_name_hear()} onclick={hear} />
				</div>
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
	.voice {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
	}
</style>
