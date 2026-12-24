<script lang="ts">
	// What the arrow beside the voice button opens: the mode, and how this
	// conversation and this device sound. Only picking a mode starts anything.
	import type { SessionListItem } from '@bindings/SessionListItem';
	import type { VoiceOverride } from '@bindings/VoiceOverride';
	import { useQueryClient } from '@tanstack/svelte-query';
	import { Icon, Text } from '@dorsk/tsumikit';
	import type { Snippet } from 'svelte';
	import EchoSelect from '#lib/components/molecules/EchoSelect.svelte';
	import SpeedSelect from '#lib/components/molecules/SpeedSelect.svelte';
	import VoiceSelect from '#lib/components/molecules/VoiceSelect.svelte';
	import { errMessage } from '#lib/api.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { endpoints, qk, useVoiceConfig } from '#lib/queries/index.ts';
	import { settings, VOICE_MODES, type VoiceMode } from '#lib/settings.svelte.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { voiceCaps } from '#lib/voice/capabilities.ts';
	import { sessionVoices, speedOf } from '#lib/voice/sessionVoices.svelte.ts';

	let {
		mode,
		session,
		glyph,
		text,
		onpick
	}: {
		mode: VoiceMode;
		session?: SessionListItem;
		glyph: Snippet<[VoiceMode, number]>;
		text: Record<VoiceMode, { label: () => string; hint: () => string }>;
		onpick: (mode: VoiceMode) => void;
	} = $props();

	const qc = useQueryClient();
	const config = useVoiceConfig();
	const over = $derived(session ? sessionVoices.override(session.id, session.voice_override) : null);
	const own = $derived(session ? sessionVoices.own(session.id, session.voice_override) : undefined);
	const account = $derived(settings.voice.voice || config.data?.tts_voice || '');
	const inherited = $derived(speedOf(null, own ?? account, settings.voice));
	const byDefault = (value: string) =>
		value ? m.voice_menu_default({ value }) : m.voice_menu_default_unnamed();

	async function save(next: VoiceOverride) {
		if (!session) return;
		const { id } = session;
		try {
			await sessionVoices.pick(id, next, async (o) => {
				await endpoints.putSessionVoice(id, o);
				await qc.invalidateQueries({ queryKey: qk.sessionsAll });
			});
		} catch (e) {
			toasts.error(m.voice_menu_failed({ error: errMessage(e) }));
		}
	}

	let modes = $state<HTMLElement>();
	const rows = () => [...(modes?.querySelectorAll<HTMLElement>('[role="radio"]') ?? [])];
	export function focus() {
		rows()[VOICE_MODES.indexOf(mode)]?.focus();
	}
	const STEP: Record<string, number> = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 };
	/** The arrows only move: a mode starts once it is picked. */
	function key(e: KeyboardEvent) {
		const step = STEP[e.key];
		if (!step) return;
		e.preventDefault();
		const all = rows();
		const at = all.indexOf(document.activeElement as HTMLElement);
		all[(at + step + all.length) % all.length]?.focus();
	}
</script>

<div class="voice-menu" data-journey="voice-menu">
	<div bind:this={modes} class="modes" role="radiogroup" aria-label={m.voice_mode_menu()} tabindex="-1" onkeydown={key}>
		{#each VOICE_MODES as id (id)}
			<!-- tsumikit-lint-ignore no-raw-control -- a radio row, as in the kit Menu -->
			<button
				type="button"
				class="row"
				data-mode={id}
				role="radio"
				aria-checked={id === mode}
				tabindex={id === mode ? 0 : -1}
				onclick={() => onpick(id)}
			>
				{@render glyph(id, 20)}
				<span class="words">
					<span>{text[id].label()}</span>
					<span class="hint">{text[id].hint()}</span>
				</span>
				<span class="check" class:on={id === mode}><Icon name="check" size={16} /></span>
			</button>
		{/each}
	</div>

	{#if session && voiceCaps(config.data).tts}
		<section class="part">
			<Text size="xs" tone="faint" weight="semibold">{m.voice_menu_session()}</Text>
			<div class="line">
				<Text size="sm">{m.settings_voice_voice_label()}</Text>
				<VoiceSelect
					config={config.data}
					value={own}
					none={byDefault(account)}
					label={m.settings_voice_voice_label()}
					onpick={(voice) => void save({ voice: voice || null, speed: null })}
				/>
			</div>
			<div class="line">
				<Text size="sm">{m.voice_menu_speed()}</Text>
				<SpeedSelect
					value={over?.speed ?? null}
					none={byDefault(`${inherited}×`)}
					label={m.voice_menu_speed()}
					onpick={(speed) => void save({ voice: own ?? null, speed })}
				/>
			</div>
		</section>
	{/if}

	<section class="part">
		<Text size="xs" tone="faint" weight="semibold">{m.voice_menu_device()}</Text>
		<div class="line">
			<Text size="sm">{m.voice_echo_label()}</Text>
			<EchoSelect />
		</div>
	</section>

	<div class="part">
		<a class="row all" href="/settings/notifications#voice">
			{m.voice_menu_all()}<Icon name="chevron-right" size={16} />
		</a>
	</div>
</div>

<style>
	.voice-menu,
	.modes,
	.part {
		display: flex;
		flex-direction: column;
	}
	.voice-menu {
		gap: var(--sp-2);
	}
	.part {
		gap: var(--sp-2);
		padding: var(--sp-2) var(--sp-3) 0;
		border-top: 1px solid var(--border);
	}
	div.part {
		padding-inline: 0;
	}
	.line {
		display: grid;
		grid-template-columns: 6rem minmax(0, 1fr);
		align-items: baseline;
		gap: var(--sp-2);
	}
	.row {
		display: flex;
		align-items: center;
		gap: var(--sp-3);
		width: 100%;
		padding: var(--sp-2) var(--sp-3);
		border: 0;
		border-radius: var(--r-sm);
		background: none;
		color: var(--text);
		font: inherit;
		font-size: var(--fs-sm);
		text-align: start;
		text-decoration: none;
	}
	.row:hover,
	.row:focus-visible {
		background: var(--bg-elevated-2);
	}
	.all {
		justify-content: space-between;
	}
	@media (pointer: coarse) {
		.row {
			min-height: var(--touch-target);
		}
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
</style>
