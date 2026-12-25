<script lang="ts">
	// What a voice bubble says, beside it, in five lines at most: the newest of what is
	// read aloud, or what the user is asked.
	import { Button, SpeechBubble } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import type { VoiceCall } from '#lib/settings.svelte.ts';
	import type { Speech } from '#lib/voice/voiceTalk.svelte.ts';

	let {
		speech,
		name,
		calls,
		current,
		color,
		from,
		tail,
		oncancel,
		onanswer
	}: {
		speech: Speech;
		/** The session whose bubble it is. */
		name: string;
		calls: readonly VoiceCall[];
		/** The session one is talking to. */
		current: string | null;
		color: string;
		/** The side its bubble is on, and how far down. */
		from: 'left' | 'right';
		tail: number;
		oncancel: () => void;
		onanswer: (id: string) => void;
	} = $props();

	let text = $state<HTMLElement>();
	let long = $state(false);
	$effect(() => {
		if (!text || speech.kind === 'hold') return;
		void speech.text;
		text.scrollTop = speech.kind === 'speaks' ? text.scrollHeight : 0;
		long = text.scrollHeight > text.clientHeight + 4;
	});

	const head = $derived.by(() => {
		if (speech.kind === 'speaks') return name;
		return speech.kind === 'hold' ? m.voice_bubble_to({ name }) : null;
	});
	const options = $derived(
		speech.kind === 'ask' ? calls.filter((c) => speech.sessions.includes(c.id)) : []
	);
	const closes = $derived(options.length === 1 && options[0].id === current);
</script>

{#snippet hold()}
	<span class="note">{m.voice_bubble_hold()}</span>
	<Button size="sm" variant="danger" onclick={oncancel}>{m.common_cancel()}</Button>
{/snippet}
{#snippet ask()}
	<span class="note ask">{closes ? m.voice_bubble_close() : m.voice_bubble_ask()}</span>
	{#each options as c (c.id)}
		<Button size="sm" variant={c.id === current && !closes ? undefined : 'primary'} onclick={() => onanswer(c.id)}>
			{closes ? m.voice_bubble_send() : m.voice_bubble_to({ name: c.name })}
		</Button>
	{/each}
	{#if closes}<Button size="sm" onclick={oncancel}>{m.common_cancel()}</Button>{/if}
{/snippet}

<SpeechBubble
	name={head ?? undefined}
	{color}
	{from}
	{tail}
	actions={speech.kind === 'hold' ? hold : speech.kind === 'ask' ? ask : undefined}
>
	{#if speech.kind !== 'hold'}
		<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
		<div class="text" class:long bind:this={text} tabindex={long ? 0 : undefined} data-kind={speech.kind}>{speech.text}</div>
	{:else}
		<span class="time" style:--call={color} style:animation-duration="{speech.ms}ms"></span>
	{/if}
</SpeechBubble>

<style>
	.text {
		min-height: 1lh;
		max-height: 5lh;
		overflow-y: auto;
		scrollbar-width: none;
		overflow-wrap: anywhere;
	}
	.text.long {
		mask: linear-gradient(to top, transparent, var(--text) 1.5lh);
	}
	.text.long[data-kind='speaks'] {
		mask: linear-gradient(transparent, var(--text) 1.5lh);
	}
	.note {
		flex: 1;
		font-size: var(--fs-xs);
		color: var(--text-muted);
	}
	.ask {
		flex-basis: 100%;
	}
	.time {
		display: block;
		height: 3px;
		margin-top: var(--sp-1);
		border-radius: 2px;
		transform-origin: left;
		background: var(--call);
		animation: fill linear both;
	}
	@keyframes fill {
		from {
			transform: scaleX(0);
		}
	}
</style>
