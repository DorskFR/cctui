<script lang="ts">
	// A modal or drawer makes everything outside it inert, the bubble and the voice
	// bar included, so the microphone's switch and what stops the reading move into
	// the header of the top one.
	import { IconButton } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';

	let { voice, reading, onstop }: { voice: LiveVoice; reading: boolean; onstop: () => void } = $props();

	const SHEETS = ['Modal', 'Drawer'].map((kind) => `dialog[data-tsu="${kind}"][open]`).join();
	const HEADS = '.sheet-head, .panel-head, .nc-head';

	let open: Element[] = [];
	let head = $state.raw<Element | null>(null);

	$effect(() => {
		const look = () => {
			const now = [...document.querySelectorAll(SHEETS)];
			open = [...open.filter((d) => now.includes(d)), ...now.filter((d) => !open.includes(d))];
			head = open.at(-1)?.querySelector(HEADS) ?? null;
		};
		look();
		const seen = new MutationObserver(look);
		seen.observe(document.body, { subtree: true, childList: true, attributeFilter: ['open'] });
		return () => seen.disconnect();
	});

	const muted = $derived(voice.muted || voice.asleep);
	const label = $derived(muted ? m.voice_live_unmute() : m.voice_live_mute());

	const into = (to: Element) => (node: HTMLElement) => {
		to.insertBefore(node, to.lastElementChild);
		return () => node.remove();
	};
</script>

{#if head && reading}
	{#key head}
		<span class="mute" data-journey="voice-modal-stop" {@attach into(head)}>
			<IconButton
				icon="stop"
				variant="ghost"
				label={m.voice_live_interrupt()}
				title={m.voice_live_interrupt()}
				onclick={onstop}
			/>
		</span>
	{/key}
{/if}
{#if head && voice.active}
	{#key head}
		<span class="mute" data-journey="voice-modal-mute" {@attach into(head)}>
			<IconButton
				icon={muted ? 'mic-off' : 'mic'}
				variant="ghost"
				tone={muted ? 'neutral' : 'accent'}
				pressed={muted}
				{label}
				title={label}
				onclick={() => voice.toggleMute()}
			/>
		</span>
	{/key}
{/if}

<style>
	.mute {
		display: inline-flex;
		flex: none;
	}
</style>
