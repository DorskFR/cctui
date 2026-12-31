<script lang="ts">
	import { IconButton } from '@dorsk/tsumikit';
	import { bubbleSelection } from './lineActions';
	import ReplyGlyph from './ReplyGlyph.svelte';
	import type { Line } from './types';
	import { m } from '#lib/paraglide/messages.js';
	import { READ_HOLD_MS, readAloud, type ReadGesture } from '#lib/voice/readAloud.svelte.ts';

	let {
		ln,
		pinnable,
		pinned = false,
		onpin,
		onsaveimage,
		oncopymarkdown,
		onbookmark,
		bookmarked = false,
		onquote,
		onspeak,
		speaking = false
	}: {
		ln: Line;
		pinnable: boolean;
		pinned?: boolean;
		onpin?: (ln: Line) => void;
		/** `from` is any node inside the line to capture. */
		onsaveimage: (from: Element, ln: Line) => void;
		oncopymarkdown: (ln: Line) => void;
		/** Omit to hide the bookmark action. */
		onbookmark?: (ln: Line) => void;
		bookmarked?: boolean;
		/** Quote this line (or the selection inside it) into the composer;
		 * omit to hide the action. */
		onquote?: (ln: Line, selection: string | null) => void;
		/** Read this line aloud; omit to hide the action. */
		onspeak?: (ln: Line, gesture?: ReadGesture) => void;
		speaking?: boolean;
	} = $props();

	let root = $state<HTMLElement>();

	const here = $derived(readAloud.key === ln.key);
	const pending = $derived(here && readAloud.pending ? readAloud.mode : null);
	const readMode = $derived(speaking && here ? readAloud.mode : null);
	const speakTitle = $derived(
		pending === 'quick'
			? m.readaloud_preparing_quick_title()
			: pending === 'full'
				? m.readaloud_preparing_full_title()
				: readMode === 'quick'
					? m.readaloud_quick_playing()
					: readMode === 'full'
						? m.readaloud_full_playing()
						: m.readaloud_hint()
	);
	const statusTitle = $derived(
		pending ? m.readaloud_preparing_tag_title() : readMode === 'quick' ? m.readaloud_quick_tag_title() : m.readaloud_full_tag_title()
	);
	const status = $derived(
		pending === 'quick'
			? m.readaloud_preparing_quick()
			: pending === 'full'
				? m.readaloud_preparing_full()
				: readMode === 'quick'
					? m.readaloud_quick_tag()
					: readMode === 'full'
						? m.readaloud_full_tag()
						: null
	);

	let holdTimer: ReturnType<typeof setTimeout> | null = null;
	let held = false;
	function pressSpeak() {
		held = false;
		releaseSpeak();
		holdTimer = setTimeout(() => {
			holdTimer = null;
			held = true;
			onspeak?.(ln, 'hold');
		}, READ_HOLD_MS);
	}
	function releaseSpeak() {
		if (holdTimer) clearTimeout(holdTimer);
		holdTimer = null;
	}
	function clickSpeak(e: MouseEvent) {
		releaseSpeak();
		if (held) {
			held = false;
			return;
		}
		onspeak?.(ln, e.shiftKey ? 'hold' : 'tap');
	}

	// Clicking collapses the selection, so it is read on pointerdown.
	let picked: string | null = null;
	function grabSelection(e: Event) {
		const line = (e.currentTarget as HTMLElement).closest('.line');
		picked = bubbleSelection(line?.querySelector('.bubble') ?? null);
	}
</script>

<span class="line-actions" bind:this={root} data-journey="line-actions">
	{#if pinnable}
		<IconButton
			inline
			glyphSize={16}
			icon="pin"
			filled={pinned}
			pressed={pinned}
			style={pinned ? '--accent: var(--warn)' : undefined}
			label={pinned ? m.conversation_unpin_label() : m.conversation_pin_label()}
			title={pinned ? m.conversation_unpin_title() : m.conversation_pin_label()}
			onclick={() => onpin?.(ln)}
		/>
	{/if}
	<IconButton
		inline
		glyphSize={16}
		icon="image"
		label={m.conversation_save_image_label()}
		title={m.conversation_save_image_label()}
		onclick={() => root && onsaveimage(root, ln)}
	/>
	<IconButton
		inline
		glyphSize={16}
		icon="markdown"
		label={m.conversation_copy_markdown_label()}
		title={m.conversation_copy_markdown_label()}
		onclick={() => oncopymarkdown(ln)}
	/>
	{#if onquote}
		<IconButton
			inline
			glyphSize={16}
			class="quote-btn"
			label={m.conversation_quote_label()}
			title={m.conversation_quote_title()}
			onpointerdown={grabSelection}
			onmousedown={grabSelection}
			onclick={() => {
				onquote?.(ln, picked);
				picked = null;
			}}
		>
			<ReplyGlyph />
		</IconButton>
	{/if}
	{#if onspeak}
		<span class="speak" aria-busy={pending ? 'true' : undefined}>
			<IconButton
				inline
				glyphSize={16}
				icon={pending ? 'loader' : speaking ? 'stop' : 'play'}
				spin={!!pending}
				pressed={speaking || !!pending}
				class="speak-btn"
				style={speaking || pending ? '--accent: var(--role-assistant)' : undefined}
				label={pending ? m.readaloud_cancel() : speaking ? m.voice_line_speaking() : m.voice_line_speak()}
				title={speakTitle}
				data-read-mode={readMode ?? undefined}
				data-pending={pending ?? undefined}
				onpointerdown={pressSpeak}
				onpointerup={releaseSpeak}
				onpointerleave={releaseSpeak}
				onpointercancel={releaseSpeak}
				oncontextmenu={(e: Event) => e.preventDefault()}
				onclick={clickSpeak}
			/>
		</span>
		{#if status}
			<span class="read-mode" role="status" title={statusTitle} data-read-mode={pending ?? readMode}>{status}</span>
		{/if}
	{/if}
	{#if onbookmark}
		<IconButton
			inline
			glyphSize={16}
			icon="bookmark"
			filled={bookmarked}
			pressed={bookmarked}
			style={bookmarked ? '--accent: var(--role-assistant)' : undefined}
			label={m.bookmarks_line_label()}
			title={bookmarked ? m.bookmarks_line_saved_title() : m.bookmarks_line_label()}
			onclick={() => onbookmark?.(ln)}
		/>
	{/if}
</span>

<style>
	.line-actions {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1);
	}
	.read-mode {
		font-size: var(--fs-xs);
		font-style: italic;
		color: var(--text-muted);
		white-space: nowrap;
		cursor: default;
		user-select: none;
	}
	.speak {
		display: contents;
		-webkit-touch-callout: none;
		user-select: none;
	}
</style>
