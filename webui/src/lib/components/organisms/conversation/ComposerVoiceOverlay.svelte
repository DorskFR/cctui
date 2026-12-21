<script lang="ts">
	import type { DictationSession } from '#lib/voice/dictationSession.svelte.ts';
	import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
	import DictationBar from './DictationBar.svelte';
	import LiveVoiceBar from './LiveVoiceBar.svelte';

	let {
		dictation,
		live,
		onstop,
		lead,
		trail
	}: {
		dictation: DictationSession;
		live?: LiveVoice;
		onstop?: () => void;
		/** Widths of the field's leading tools and of its Send slot, left uncovered. */
		lead: number;
		trail: number;
	} = $props();
</script>

<div class="overlay">
	<div class="cover"></div>
	<div class="strip" style:padding-inline-start="{lead}px" style:padding-inline-end="{trail}px">
		<div class="bar">
			{#if live?.active}
				<LiveVoiceBar voice={live} onstop={() => onstop?.()} />
			{:else}
				<DictationBar {dictation} confirm={false} showMode />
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
</style>
