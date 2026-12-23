<script lang="ts">
	import { Button, IconButton } from '@dorsk/tsumikit';
	import { goto } from '$app/navigation';
	import { sessionHref } from '#lib/sessionFailureToast.ts';
	import type { LiveSession } from '#lib/voice/liveSession.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { liveLabel } from './conversation/liveLabel';
	import LiveVoiceWave from './conversation/LiveVoiceWave.svelte';

	let {
		session,
		here = null,
		dockRight = null
	}: {
		session: LiveSession;
		/** The session on screen, when voice can move there. */
		here?: string | null;
		dockRight?: string | null;
	} = $props();

	const voice = $derived(session.voice);
	const name = $derived(session.sessionName);

	let height = $state(0);
	const GAP_PX = 8;

	/** What sits on the bottom edge (toasts, the feedback launcher) reads these
	 *  to stay above the bubble. */
	$effect(() => {
		const root = document.documentElement.style;
		root.setProperty(
			'--voice-bubble-top',
			`calc(max(var(--bottom-chrome), var(--composer-row-clear, 0px)) + ${height + GAP_PX}px)`
		);
		return () => {
			root.removeProperty('--voice-bubble-top');
		};
	});

	let el = $state<HTMLElement>();
	const DOUBLE_TAP_MS = 400;

	/** The bubble goes away under the finger: the second half of a double tap
	 *  must not press what was beneath it. */
	function shield() {
		const box = el?.getBoundingClientRect();
		if (!box) return;
		const swallow = (e: MouseEvent) => {
			const inside =
				e.clientX >= box.left && e.clientX <= box.right && e.clientY >= box.top && e.clientY <= box.bottom;
			if (!inside || el?.contains(e.target as Node)) return;
			e.preventDefault();
			e.stopPropagation();
		};
		window.addEventListener('click', swallow, true);
		setTimeout(() => window.removeEventListener('click', swallow, true), DOUBLE_TAP_MS);
	}

	function open() {
		if (!session.sessionId) return;
		shield();
		void goto(sessionHref(session.sessionId));
	}

	function talkHere() {
		if (!here) return;
		shield();
		voice.focus(here);
	}

	function stop() {
		shield();
		const focused = el?.contains(document.activeElement);
		session.end();
		if (!focused) return;
		const main = document.querySelector<HTMLElement>('main');
		main?.setAttribute('tabindex', '-1');
		main?.focus({ preventScroll: true });
	}
</script>

<div
	class="bubble"
	role="region"
	aria-label={m.voice_live_bubble({ session: name })}
	data-journey="voice-bubble"
	data-status={voice.status}
	style:--bubble-dock={dockRight ?? '0px'}
	bind:offsetHeight={height}
	bind:this={el}
>
	<Button
		variant="ghost"
		style="flex: 1; min-width: 0; height: var(--box-md); padding: 0 var(--sp-1) 0 var(--sp-3)"
		aria-label={m.voice_live_back({ session: name })}
		title={m.voice_live_back({ session: name })}
		onclick={open}
	>
		<span class="body">
			<span class="wave"><LiveVoiceWave {voice} /></span>
			<span class="words">
				<span class="name">{name}</span>
				<span class="status" role="status">{liveLabel(voice)}</span>
			</span>
		</span>
	</Button>
	{#if here}
		<IconButton
			icon="arrow-down"
			box="md"
			size={20}
			variant="ghost"
			label={m.voice_live_here()}
			title={m.voice_live_here()}
			onclick={talkHere}
		/>
	{/if}
	<IconButton
		icon={voice.muted ? 'mic-off' : 'mic'}
		box="md"
		size={20}
		variant="ghost"
		pressed={voice.muted}
		label={voice.muted ? m.voice_live_unmute() : m.voice_live_mute()}
		title={voice.muted ? m.voice_live_unmute() : m.voice_live_mute()}
		onclick={() => voice.toggleMute()}
	/>
	<IconButton
		icon="x"
		box="md"
		size={20}
		variant="ghost"
		label={m.voice_live_stop()}
		title={m.voice_live_stop()}
		onclick={stop}
	/>
</div>

<style>
	/* Above the drawer, whose composer it sits on top of; below modals. */
	.bubble {
		position: fixed;
		right: calc(var(--bubble-dock) + var(--safe-right, 0px) + var(--sp-2));
		bottom: calc(max(var(--bottom-chrome), var(--composer-row-clear, 0px)) + var(--sp-2));
		z-index: calc(var(--z-drawer) + 1);
		display: flex;
		align-items: center;
		max-width: min(20rem, calc(100vw - 2 * var(--sp-2)));
		padding: var(--sp-0-5) var(--sp-1) var(--sp-0-5) 0;
		border-radius: var(--r-pill);
		background: var(--bg-elevated-2);
		box-shadow:
			0 0 0 1px var(--border),
			var(--shadow-lg);
	}
	.body {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
	}
	.wave {
		display: flex;
		flex: none;
		width: 2.5rem;
	}
	.words {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		min-width: 0;
		line-height: var(--lh-tight, 1.25);
	}
	.name {
		max-width: 100%;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: var(--fs-sm);
	}
	.status {
		font-size: var(--fs-xs);
		font-weight: var(--fw-normal, 400);
		color: var(--text-muted);
	}
</style>
