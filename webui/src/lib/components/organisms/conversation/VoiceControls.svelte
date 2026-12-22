<script lang="ts">
	import { Icon, IconButton, Menu, type MenuItem } from '@dorsk/tsumikit';
	import { settings, VOICE_MODES, type VoiceMode } from '#lib/settings.svelte.ts';
	import type { DictationSession } from '#lib/voice/dictationSession.svelte.ts';
	import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		dictation,
		disabled = false,
		live,
		onlive
	}: {
		dictation: DictationSession;
		disabled?: boolean;
		/** The live loop, while it runs. */
		live?: Pick<LiveVoice, 'whisper'>;
		/** Starts live voice, or leaves it; `keep` delivers what was just said.
		 *  Absent where only dictation is offered. */
		onlive?: (keep?: boolean) => void;
	} = $props();

	const TEXT: Record<VoiceMode, { label: () => string; hint: () => string; start: () => string }> = {
		mic: { label: m.voice_mode_mic, hint: m.voice_mode_mic_hint, start: m.voice_dictate_hint },
		voice: { label: m.voice_mode_voice, hint: m.voice_mode_voice_hint, start: m.voice_mode_start_voice },
		whisper: { label: m.voice_mode_whisper, hint: m.voice_mode_whisper_hint, start: m.voice_mode_start_whisper }
	};

	const mode: VoiceMode = $derived.by(() => {
		if (live) return live.whisper ? 'whisper' : 'voice';
		return dictation.active || !onlive ? 'mic' : settings.voice.mode;
	});
	const running = $derived(!!live || dictation.phase === 'recording');
	const label = $derived(live ? m.voice_live_stop() : TEXT[mode].start());
	let open = $state(false);

	const items: MenuItem[] = $derived(
		VOICE_MODES.map((id) => ({
			id,
			label: TEXT[id].label(),
			pressed: id === mode,
			content: row,
			onselect: () => pick(id)
		}))
	);

	/** Picking a mode starts it, or moves the one running over to it. */
	function pick(next: VoiceMode) {
		settings.setVoice({ mode: next });
		if (next === 'mic') {
			if (live) onlive?.(true);
			if (!dictation.active) dictation.toggle();
			return;
		}
		if (dictation.phase === 'recording') dictation.toggle();
		if (!live) onlive?.();
	}
	function press(e: PointerEvent) {
		if (mode === 'mic') dictation.press(e);
	}
	/** Live voice starts on the click: a touch's pointerdown does not unlock audio. */
	function click() {
		if (mode !== 'mic') onlive?.();
	}
	function key(e: KeyboardEvent) {
		if (onlive && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
			e.preventDefault();
			open = true;
		} else if (mode === 'mic') dictation.key(e);
	}
</script>

{#snippet ear()}
	<path d="M6 8.5a6.5 6.5 0 1 1 13 0c0 6-6 6-6 10a3.5 3.5 0 1 1-7 0" />
	<path d="M15 8.5a2.5 2.5 0 0 0-5 0v1a2 2 0 1 1 0 4" />
{/snippet}

{#snippet glyph(id: VoiceMode, size: number)}
	{#if id === 'whisper'}
		<Icon {size}>{@render ear()}</Icon>
	{:else}
		<Icon name={id === 'voice' ? 'audio-lines' : 'mic'} {size} />
	{/if}
{/snippet}

{#snippet row(item: MenuItem)}
	{@const id = item.id as VoiceMode}
	<span class="row" data-mode={id}>
		{@render glyph(id, 20)}
		<span class="words">
			<span>{item.label}</span>
			<span class="hint">{TEXT[id].hint()}</span>
		</span>
		<span class="check" class:on={item.pressed}><Icon name="check" size={16} /></span>
	</span>
{/snippet}

<span class="voice-controls" data-journey="voice-controls">
	<IconButton
		icon={mode === 'voice' ? 'audio-lines' : 'mic'}
		box="md"
		size={20}
		variant="ghost"
		pressed={running}
		{disabled}
		{label}
		title={label}
		data-mode={mode}
		style="touch-action: none; user-select: none; -webkit-touch-callout: none;"
		oncontextmenu={(e: MouseEvent) => e.preventDefault()}
		onpointerdown={press}
		onclick={click}
		onkeydown={key}
		children={mode === 'whisper' ? ear : undefined}
	/>
	{#if onlive}
		<Menu
			label={m.voice_mode_menu()}
			title={m.voice_mode_menu()}
			{items}
			{disabled}
			box="md"
			variant="ghost"
			placement="top-start"
			style="width: var(--voice-caret); min-width: var(--voice-caret)"
			bind:open
		>
			{#snippet trigger()}<Icon name="chevron-up" size={16} />{/snippet}
		</Menu>
	{/if}
</span>

<style>
	.voice-controls {
		--voice-caret: 1.5rem;
		display: inline-flex;
		align-items: center;
	}
	.row {
		display: flex;
		flex: 1;
		align-items: center;
		gap: var(--sp-3);
	}
	.words {
		display: flex;
		flex: 1;
		flex-direction: column;
		gap: var(--sp-0-5);
	}
	.hint {
		font-size: var(--fs-xs);
		color: var(--text-muted);
	}
	.check {
		display: inline-flex;
		visibility: hidden;
		color: var(--accent);
	}
	.check.on {
		visibility: visible;
	}
	@media (pointer: coarse) {
		.voice-controls {
			--voice-caret: var(--box-md);
		}
	}
</style>
