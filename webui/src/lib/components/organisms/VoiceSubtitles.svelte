<script lang="ts">
	// What the user says to a session, as subtitles over the bottom of any page.
	import { fade } from 'svelte/transition';
	import type { Words } from '#lib/voice/voiceTalk.svelte.ts';

	let {
		words,
		to
	}: {
		words: Words;
		/** The session they go to, when it is not on screen. */
		to?: string;
	} = $props();
</script>

<div class="subs" data-journey="voice-subtitles" out:fade={{ duration: 300 }}>
	<p>
		{#if to}<b>{to}:</b>{/if}
		<!-- The newest lines stay in view while the text grows. -->
		<span class="lines"><span>{words.text}</span></span>
	</p>
</div>

<style>
	.subs {
		position: fixed;
		inset: auto var(--sp-3) calc(max(var(--bottom-chrome), var(--composer-row-clear, 0px)) + var(--sp-2));
		z-index: calc(var(--z-drawer) + 2);
		display: flex;
		justify-content: center;
		pointer-events: none;
	}
	p {
		display: flex;
		gap: var(--sp-1);
		max-width: 40rem;
		margin: 0;
		padding: var(--sp-1) var(--sp-3);
		border-radius: var(--r-md);
		background: color-mix(in srgb, var(--bg) 88%, transparent);
		box-shadow: 0 0 0 1px var(--border);
		color: var(--text);
		font-size: var(--fs-base);
		line-height: 1.4;
	}
	b {
		flex: none;
	}
	.lines {
		display: flex;
		flex-direction: column;
		justify-content: flex-end;
		min-width: 0;
		max-height: 2lh;
		overflow: hidden;
		overflow-wrap: anywhere;
	}
</style>
