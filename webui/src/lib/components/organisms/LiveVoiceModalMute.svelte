<script lang="ts">
	// A modal makes everything outside it inert, the bubble and the voice bar
	// included, so the microphone's switch moves into the modal on top.
	import { IconButton } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';

	let { voice }: { voice: LiveVoice } = $props();

	let open: Element[] = [];
	let head = $state.raw<Element | null>(null);

	$effect(() => {
		const look = () => {
			const now = [...document.querySelectorAll('dialog[data-tsu="Modal"][open]')];
			open = [...open.filter((d) => now.includes(d)), ...now.filter((d) => !open.includes(d))];
			head = open.at(-1)?.querySelector('.sheet-head') ?? null;
		};
		look();
		const seen = new MutationObserver(look);
		seen.observe(document.body, { subtree: true, childList: true, attributeFilter: ['open'] });
		return () => seen.disconnect();
	});

	const label = $derived(voice.muted ? m.voice_live_unmute() : m.voice_live_mute());

	const into = (to: Element) => (node: HTMLElement) => {
		to.insertBefore(node, to.lastElementChild);
	};
</script>

{#if head}
	{#key head}
		<span class="mute" data-journey="voice-modal-mute" {@attach into(head)}>
			<IconButton
				icon={voice.muted ? 'mic-off' : 'mic'}
				variant="ghost"
				tone={voice.muted ? 'neutral' : 'accent'}
				pressed={voice.muted}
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
