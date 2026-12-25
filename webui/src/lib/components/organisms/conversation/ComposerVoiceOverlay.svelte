<script lang="ts">
	import type { DictationSession } from '#lib/voice/dictationSession.svelte.ts';
	import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import DictationBar from './DictationBar.svelte';
	import LiveVoiceBar from './LiveVoiceBar.svelte';

	let {
		dictation,
		live,
		lead,
		trail,
		lineButton = $bindable(),
		onopen,
		onpaste
	}: {
		dictation: DictationSession;
		/** The call this line stands for; a click or a key on it opens the field. */
		live?: LiveVoice;
		/** Widths of the field's leading tools and of its Send slot, left uncovered. */
		lead: number;
		trail: number;
		lineButton?: HTMLButtonElement;
		onopen?: () => void;
		onpaste?: (e: ClipboardEvent) => void;
	} = $props();

	/** Keys that write: a letter, or the first of a composed one. */
	const writes = (e: KeyboardEvent) =>
		(e.key.length === 1 && ((!e.ctrlKey && !e.metaKey) || e.getModifierState('AltGraph'))) ||
		['Dead', 'Process', 'Unidentified'].includes(e.key);

	function onkeydown(e: KeyboardEvent) {
		const press = e.key === 'Enter' || e.key === ' ';
		if (!press && !writes(e)) return;
		// A press must not reach the field; a letter must.
		if (press) e.preventDefault();
		e.stopPropagation();
		onopen?.();
	}
</script>

<div class="overlay">
	<div class="cover"></div>
	<div class="strip" style:padding-inline-start="{lead}px" style:padding-inline-end="{trail}px">
		<div class="bar">
			{#if live}
				<!-- tsumikit-lint-ignore no-raw-control -- the empty surface of the line, no button to look at -->
				<button
					class="open"
					type="button"
					aria-label={m.composer_voice_write()}
					title={m.composer_voice_write()}
					style:inset-inline="{lead}px {trail}px"
					bind:this={lineButton}
					onclick={onopen}
					{onkeydown}
					{onpaste}
				></button>
				<LiveVoiceBar voice={live} />
			{:else}
				<DictationBar {dictation} confirm={false} />
			{/if}
		</div>
	</div>
</div>

<style>
	.overlay {
		position: absolute;
		inset: 0;
		z-index: 2;
		display: flex;
		flex-direction: column;
		overflow: hidden;
		border: var(--sp-px) solid var(--accent);
		border-radius: var(--r-md);
		pointer-events: none;
	}
	.cover {
		flex: 1;
		min-height: 0;
		background: var(--bg-elevated);
		pointer-events: auto;
	}
	.strip {
		flex: none;
		display: flex;
		height: min(100%, calc(var(--control-height-default) - var(--sp-px)));
	}
	.bar {
		flex: 1;
		min-width: 0;
		display: flex;
		align-items: center;
		padding-inline: var(--sp-1) var(--sp-2);
		background: var(--bg-elevated);
		pointer-events: auto;
	}
	.open {
		position: absolute;
		inset-block: 0;
		padding: 0;
		border: 0;
		border-radius: var(--r-sm);
		background: none;
		cursor: text;
		pointer-events: auto;
	}
	/* The ring the message field has, around the whole line. */
	.open:focus-visible {
		outline: none;
	}
	.overlay:has(.open:focus-visible) {
		outline: 2px solid var(--accent);
		outline-offset: 2px;
	}
</style>
