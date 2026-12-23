<script lang="ts">
	// What a voice bubble says, beside it, in five lines at most: the newest of what is
	// read aloud, or what the user is asked.
	import { Button } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import type { VoiceCall } from '#lib/settings.svelte.ts';
	import type { Speech } from '#lib/voice/voiceTalk.svelte.ts';

	let {
		speech,
		name,
		calls,
		current,
		oncancel,
		onanswer
	}: {
		speech: Speech;
		/** The session whose bubble it is. */
		name: string;
		calls: readonly VoiceCall[];
		/** The session one is talking to. */
		current: string | null;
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

{#if head}<span class="head">{head}</span>{/if}
{#if speech.kind !== 'hold'}
	<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
	<div class="text" class:long bind:this={text} tabindex={long ? 0 : undefined} data-kind={speech.kind}>{speech.text}</div>
{/if}
{#if speech.kind === 'hold'}
	<div class="act">
		<span class="note">{m.voice_bubble_hold()}</span>
		<Button variant="danger" onclick={oncancel}>{m.common_cancel()}</Button>
	</div>
	<span class="time" style:animation-duration="{speech.ms}ms"></span>
{:else if speech.kind === 'ask'}
	<span class="note ask">{closes ? m.voice_bubble_close() : m.voice_bubble_ask()}</span>
	<div class="act wrap">
		{#each options as c (c.id)}
			<Button variant={c.id === current && !closes ? undefined : 'primary'} onclick={() => onanswer(c.id)}>
				{closes ? m.voice_bubble_send() : m.voice_bubble_to({ name: c.name })}
			</Button>
		{/each}
		{#if closes}
			<Button onclick={oncancel}>{m.common_cancel()}</Button>
		{/if}
	</div>
{/if}

<style>
	.head {
		display: block;
		padding: var(--sp-2) var(--sp-3) 0;
		font-size: var(--fs-xs);
		font-weight: var(--fw-bold, 700);
		color: var(--call);
	}
	.text {
		flex: 0 1 auto;
		min-height: calc(1lh + var(--sp-2));
		max-height: calc(5lh + var(--sp-2));
		overflow-y: auto;
		scrollbar-width: none;
		padding: var(--sp-0-5) var(--sp-3) var(--sp-2);
		font-size: var(--fs-sm);
		overflow-wrap: anywhere;
	}
	.text.long {
		mask: linear-gradient(to top, transparent, var(--text) 1.5lh);
	}
	.text.long[data-kind='speaks'] {
		mask: linear-gradient(transparent, var(--text) 1.5lh);
	}
	.note {
		font-size: var(--fs-xs);
		color: var(--text-muted);
	}
	.ask {
		display: block;
		padding: 0 var(--sp-3) var(--sp-2);
	}
	.act {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--sp-2);
		padding: 0 var(--sp-2) var(--sp-2) var(--sp-3);
	}
	.wrap {
		flex-wrap: wrap;
		justify-content: flex-start;
		padding-left: var(--sp-2);
	}
	.time {
		position: absolute;
		left: 0;
		bottom: 0;
		height: 3px;
		width: 100%;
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
