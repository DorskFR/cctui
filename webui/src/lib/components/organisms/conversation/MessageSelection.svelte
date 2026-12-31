<script lang="ts">
	// Copy or answer the text selected inside one message.
	import { IconButton } from '@dorsk/tsumikit';
	import SelectionBar from '#lib/components/molecules/SelectionBar.svelte';
	import { copyText } from '#lib/clipboard.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { rangeMarkdown, selectedRange } from '#lib/selectionMarkdown.ts';
	import ReplyGlyph from './ReplyGlyph.svelte';
	import { dockRect, inSight, touchFirst } from './selectionRect';

	let {
		scroller,
		sessionId,
		onreply
	}: {
		scroller: HTMLElement | null | undefined;
		sessionId: string;
		onreply?: (markdown: string) => void;
	} = $props();

	const touch = touchFirst();
	let bar = $state<SelectionBar>();
	let pressed = false;
	let timer: ReturnType<typeof setTimeout> | undefined;

	function selected(): { bubble: Element; range: Range } | null {
		const node = window.getSelection()?.anchorNode;
		const from = node instanceof Element ? node : node?.parentElement;
		const start = window.getSelection()?.rangeCount ? window.getSelection()?.getRangeAt(0).startContainer : null;
		const at = start instanceof Element ? start : start?.parentElement;
		const bubble = at?.closest('.bubble') ?? from?.closest('.bubble');
		if (!bubble || !scroller?.contains(bubble)) return null;
		const range = selectedRange(bubble);
		return range && { bubble, range };
	}

	function rect(): DOMRect | null {
		const s = selected();
		if (!s || !scroller) return null;
		const seen = inSight(s.range.getBoundingClientRect(), scroller.getBoundingClientRect());
		if (!seen || !touch) return seen;
		const lines = s.range.getClientRects();
		return dockRect(scroller, { end: lines[lines.length - 1] ?? seen });
	}

	function settle() {
		clearTimeout(timer);
		if (pressed) return bar?.hide();
		timer = setTimeout(() => bar?.show(), touch ? 250 : 80);
	}

	function markdown(): string {
		const s = selected();
		return s ? rangeMarkdown(s.bubble, s.range) : '';
	}
	function copy() {
		const text = markdown();
		bar?.hide();
		if (text) void copyText(text, m.conversation_copied_markdown());
	}
	function reply() {
		const text = markdown();
		bar?.hide();
		window.getSelection()?.removeAllRanges();
		if (text) onreply?.(text);
	}

	$effect(() => {
		void sessionId;
		return () => {
			clearTimeout(timer);
			bar?.hide();
		};
	});
</script>

<svelte:document
	onselectionchange={settle}
	onpointerdown={(e) => {
		if ((e.target as Element | null)?.closest?.('[data-testid="selection-bar"]')) return;
		pressed = e.pointerType !== 'touch';
	}}
	onpointerup={() => {
		if (!pressed) return;
		pressed = false;
		settle();
	}}
	onpointercancel={() => (pressed = false)}
/>

<SelectionBar bind:this={bar} label={m.format_selection_message()} {rect}>
	<IconButton icon="copy" box={touch ? 'md' : 'sm'} size={touch ? 18 : 16} label={m.format_copy()} onclick={copy} />
	{#if onreply}
		<IconButton box={touch ? 'md' : 'sm'} size={touch ? 18 : 16} label={m.format_reply()} onclick={reply}>
			<ReplyGlyph />
		</IconButton>
	{/if}
</SelectionBar>
