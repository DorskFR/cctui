<script lang="ts">
	// The upper part of a bubble's menu: which session it is and what it is called by, and the
	// voice and speed it speaks with. All count at once, also while live voice runs.
	import { useQueryClient } from '@tanstack/svelte-query';
	import { IconButton, Input, SettingRow } from '@dorsk/tsumikit';
	import { onDestroy, tick } from 'svelte';
	import AccountBadge from '#lib/components/molecules/AccountBadge.svelte';
	import SpeedSelect from '#lib/components/molecules/SpeedSelect.svelte';
	import VoiceSelect from '#lib/components/molecules/VoiceSelect.svelte';
	import { m } from '#lib/paraglide/messages.js';
	import { useVoiceConfig } from '#lib/queries/index.ts';
	import { settings, type VoiceCall } from '#lib/settings.svelte.ts';
	import { voiceCaps } from '#lib/voice/capabilities.ts';
	import { saveVoice } from '#lib/voice/saveVoice.ts';
	import { sessionVoices } from '#lib/voice/sessionVoices.svelte.ts';
	import { blocks, nameHint, nameIssue } from '#lib/voice/voiceName.ts';

	let {
		call,
		title,
		account: owner,
		dropped
	}: {
		call: VoiceCall;
		/** The session's own name. */
		title: string;
		/** The account it runs on. */
		account?: string | null;
		/** Escape closed the menu. */
		dropped: () => boolean;
	} = $props();

	const qc = useQueryClient();
	const config = useVoiceConfig();
	// svelte-ignore state_referenced_locally
	const { id } = call;
	// svelte-ignore state_referenced_locally
	let name = $state(call.name);
	let renaming = $state(false);
	let head = $state<HTMLElement>();
	const others = $derived(settings.voice.sessions.filter((s) => s.id !== id).map((s) => s.name));
	const issue = $derived(name.trim() === call.name ? null : nameIssue(name, others));
	const spoken = $derived(sessionVoices.resolve(id));
	const own = $derived(spoken.voice ?? undefined);
	const speed = $derived(spoken.speed);
	const account = $derived(settings.voice.voice || config.data?.tts_voice || '');

	function save() {
		const next = name.trim();
		const { sessions } = settings.voice;
		const now = sessions.find((s) => s.id === id);
		if (!now || now.name === next || blocks(nameIssue(next, others))) return;
		settings.setVoice({ sessions: sessions.map((s) => (s.id === id ? { ...s, name: next } : s)) });
	}
	async function rename() {
		renaming = true;
		await tick();
		head?.querySelector('input')?.select();
	}
	function renamed() {
		// Escape takes the field away, which blurs it.
		if (dropped()) return;
		save();
		if (!blocks(issue)) renaming = false;
	}
	// A tap beside the menu takes the field away without a blur.
	onDestroy(() => {
		if (!dropped()) save();
	});
</script>

<div class="head" bind:this={head}>
	<div class="who">
		{#if renaming}
			<Input
				size="sm"
				bind:value={name}
				aria-label={m.voice_bubble_rename()}
				autocomplete="off"
				autocapitalize="words"
				maxlength={24}
				invalid={blocks(issue)}
				onenter={renamed}
				onblur={renamed}
			/>
		{:else}
			<b>{name.trim() || call.name}</b>
		{/if}
		<small>
			{#if owner}<AccountBadge name={owner} />{/if}
			<span>{title}</span>
		</small>
	</div>
	{#if !renaming}
		<IconButton icon="edit" box="lg" size={16} label={m.voice_bubble_rename()} title={m.voice_bubble_rename()} onclick={rename} />
	{/if}
</div>
{#if issue}<p role="status" class:bad={blocks(issue)}>{nameHint(issue, name)}</p>{/if}
{#if voiceCaps(config.data).tts}
	<SettingRow label={m.settings_voice_voice_label()} value={own ?? account}>
		<VoiceSelect
			config={config.data}
			value={own}
			none={account ? m.voice_menu_default({ value: account }) : m.voice_menu_default_unnamed()}
			label={m.settings_voice_voice_label()}
			variant="ghost"
			onpick={(voice) => void saveVoice(qc, id, { voice: voice || null, speed })}
		/>
	</SettingRow>
	<SettingRow label={m.voice_menu_speed()} value="{speed ?? settings.voice.speed}×">
		<SpeedSelect
			value={speed}
			none={m.voice_menu_default({ value: `${settings.voice.speed}×` })}
			label={m.voice_menu_speed()}
			variant="ghost"
			onpick={(speed) => void saveVoice(qc, id, { voice: own ?? null, speed })}
		/>
	</SettingRow>
{/if}

<style>
	.head {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-height: var(--touch-target);
		padding: var(--sp-1) 0 var(--sp-1) var(--sp-3);
	}
	.who {
		flex: 1;
		min-width: 0;
	}
	b {
		display: block;
		overflow: hidden;
		font-size: var(--fs-lg);
		font-weight: var(--fw-semibold);
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	small {
		display: flex;
		align-items: center;
		gap: var(--sp-1);
		color: var(--text-muted);
		font-size: var(--fs-xs);
	}
	small span {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	p {
		margin: 0;
		padding: 0 var(--sp-3) var(--sp-1);
		font-size: var(--fs-xs);
		color: var(--warn);
	}
	p.bad {
		color: var(--danger);
	}
</style>
