<script lang="ts">
	import { transcriptFoot } from '#lib/composerClearance.ts';
	import { spokenLineKey } from '#lib/voice/spokenLine.ts';
	import AskQuestionCard from '#lib/components/organisms/AskQuestionCard.svelte';
	import PlanCard from '#lib/components/organisms/PlanCard.svelte';
	import TodoCard from '#lib/components/organisms/TodoCard.svelte';
	import { Button, EmptyState, Text } from '@dorsk/tsumikit';
	import BoundaryLine from './BoundaryLine.svelte';
	import ConversationLine from './ConversationLine.svelte';
	import FollowupMarker from './FollowupMarker.svelte';
	import { THREAD_START_KEY } from './threadView';
	import LivePrompts from './LivePrompts.svelte';
	import MessageBubble from './MessageBubble.svelte';
	import MessageSelection from './MessageSelection.svelte';
	import TurnSummaryFooter from './TurnSummaryFooter.svelte';
	import { latestTodoLineKey } from './format';
	import { askLineKey, pairAskAnswers } from './askAnswer';
	import { NO_HEAD_HIDDEN, atHeadOfTranscript, type HeadHidden } from './headHidden';
	import { copyLineMarkdown, saveLineImage } from './lineActions';
	import { setBubbleExpansions, type ScrollController } from './scroll.svelte';
	import type { ConversationStream } from './stream.svelte';
	import type { RenderWindow } from './jump';
	import type { Line } from './types';
	import type { PluginActionButton } from '#lib/plugins/types.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { tick, untrack, type Snippet } from 'svelte';
	import type { Attachment } from 'svelte/attachments';

	let {
		stream,
		scroll,
		sessionId,
		viewKey = sessionId,
		lines,
		drafts = [],
		isLoading,
		canFetchOlder = false,
		fetchingOlder = false,
		onfetcholder,
		headHidden = NO_HEAD_HIDDEN,
		onrevealhead,
		archived,
		askPreambleHtml,
		planPreambleHtml,
		promptsDocked = false,
		scope,
		onedit,
		onrespondperm,
		onopenterminal,
		forkable = false,
		selectMode = false,
		selected = new Set<string>(),
		onforkfrom,
		onforkafter,
		ontoggleselect,
		pinnedSeqs = new Set<number>(),
		onpin,
		jumper = $bindable(),
		focusTs = null,
		onbookmark,
		isBookmarked,
		pluginActionsFor,
		onspeak,
		speakingKey = null,
		sounding = null,
		onpluginaction,
		onquote,
		onreply,
		anchor = null,
		onopengeneration,
		writing = false,
		tail
	}: {
		/** Live-stream controller. Passed whole rather than as a dozen
		 * pass-through props; its `$state` fields stay reactive when read through it. */
		stream: ConversationStream;
		scroll: ScrollController;
		sessionId: string;
		/** Changes only when the pane leaves its thread; resets the render window. */
		viewKey?: string;
		lines: Line[];
		/** Answers still being written, below the last line. */
		drafts?: Line[];
		isLoading: boolean;
		// Server-side paging: more history exists beyond the fetched window.
		canFetchOlder?: boolean;
		fetchingOlder?: boolean;
		onfetcholder?: () => Promise<void>;
		/** Renderable rows the filter hides ahead of the oldest rendered one. */
		headHidden?: HeadHidden;
		onrevealhead?: (categories: HeadHidden['categories']) => void;
		archived: boolean;
		askPreambleHtml: string | null;
		planPreambleHtml: string | null;
		/** The open prompts show above the composer, so not here as well. */
		promptsDocked?: boolean;
		scope?: string;
		onedit: (text: string, ts: number) => void;
		onrespondperm: (requestId: string, allow: boolean, optionId?: string) => void;
		onopenterminal?: () => void;
		// Subset-fork affordances; off for codex/archived sessions.
		forkable?: boolean;
		selectMode?: boolean;
		selected?: Set<string>;
		onforkfrom?: (messageId: string) => void;
		onforkafter?: (messageId: string) => void;
		ontoggleselect?: (messageId: string) => void;
		pinnedSeqs?: Set<number>;
		onpin?: (ln: Line) => void;
		/** Bound out: the render-window half of `ensureSeqVisible` lives here,
		 *  since `renderLimit` is component state. */
		jumper?: RenderWindow;
		/** `ts` of the searched-for message, when opened from a search hit; gets
		 *  the persistent focus ring and is scrolled to on open. */
		focusTs?: number | null;
		onbookmark?: (ln: Line) => void;
		isBookmarked?: (ln: Line) => boolean;
		/** Buttons runtime plugins contribute to an assistant line. */
		pluginActionsFor?: (ln: Line) => PluginActionButton[];
		onpluginaction?: (a: PluginActionButton) => void;
		/** Quote a line into the composer; omit to hide the action. */
		onquote?: (ln: Line, selection: string | null) => void;
		/** Reply to the selected text, given as Markdown; omit without a composer. */
		onreply?: (markdown: string) => void;
		/** Read an assistant line aloud; omit to hide the action. */
		onspeak?: (ln: Line) => void;
		/** `lineKey` of the line being read aloud, if any. */
		speakingKey?: string | null;
		/** The sentence live voice is saying. */
		sounding?: string | null;
		/** Scroll this row to the top once; a new `tick` scrolls again. */
		anchor?: { key: string; tick: number } | null;
		onopengeneration?: (sessionId: string) => void;
		/** What the user just said is being written down. */
		writing?: boolean;
		/** Rendered after the last line, inside the scroller. */
		tail?: Snippet;
	} = $props();

	setBubbleExpansions(untrack(() => scroll.expansions));

	const followTail: Attachment<HTMLElement> = (node) => {
		if (typeof ResizeObserver === 'undefined') return;
		const ro = new ResizeObserver(() => scroll.followIfStuck());
		ro.observe(node);
		return () => ro.disconnect();
	};

	// ── Lazy render of large transcripts ───────────────────
	// Mounting an entire long conversation (hundreds of tool calls + results, each
	// running the markdown/highlight pipeline) blocks the open for seconds. Render
	// only the most recent `renderLimit` lines initially and expose a "load older"
	// control that reveals more upward, in chunks. New live events always fall
	// inside the tail window, so auto-scroll-to-bottom is unaffected.
	const RENDER_CHUNK = 60;
	let renderLimit = $state(RENDER_CHUNK);
	// Reset the window when the open session changes.
	$effect(() => {
		void viewKey;
		renderLimit = RENDER_CHUNK;
	});
	const hiddenOlder = $derived(Math.max(0, lines.length - renderLimit));
	jumper = {
		isRendered: (seq: number) => {
			const i = lines.findIndex((l) => l.seq === seq);
			return i >= 0 && i >= lines.length - renderLimit;
		},
		grow: () => scroll.holdForPrepend(() => (renderLimit += RENDER_CHUNK))
	};
	const visibleLines = $derived(hiddenOlder > 0 ? lines.slice(hiddenOlder) : lines);
	const rows = $derived(drafts.length && !isLoading ? [...visibleLines, ...drafts] : visibleLines);
	// Before the paint, so a new line of a draft is never drawn below the edge.
	$effect(() => {
		if (!drafts.length) return;
		untrack(scroll.followGrowth);
	});
	/** A finished message keeps the element its draft was drawn in. */
	function rowKey(ln: Line): string | undefined {
		if (ln.role !== 'assistant' || ln.draft || ln.sessionId) return ln.key;
		const was = stream.draftOf?.(ln.ts, ln.text ?? '');
		return was ? `draft:${was}` : ln.key;
	}
	const atStart = $derived(atHeadOfTranscript(hiddenOlder, canFetchOlder));
	const latestTodoKey = $derived(latestTodoLineKey(lines));
	const asks = $derived(pairAskAnswers(lines));
	export async function loadOlder() {
		if (hiddenOlder === 0 && canFetchOlder && onfetcholder) await onfetcholder();
		scroll.holdForPrepend(() => (renderLimit += RENDER_CHUNK));
	}

	// ── Search focus ────────────────────────────────────────────────────────
	// Matched by `ts` rather than causal seq: `Line` carries no seq today. The
	// drawer resolves focusSeq → focusTs from the raw events.
	const focusIdx = $derived(focusTs == null ? -1 : lines.findIndex((l) => l.ts === focusTs));
	// The focused line is usually far above the tail render window; widen the
	// window so it mounts at all.
	$effect(() => {
		if (focusIdx < 0) return;
		const needed = lines.length - focusIdx + RENDER_CHUNK;
		if (needed > renderLimit) renderLimit = needed;
	});

	// Dropped on the first real scroll gesture, so the ring marks the hit
	// without following the user around the transcript.
	let ringDismissedAt = $state(0);
	$effect(() => {
		void focusTs;
		ringDismissedAt = untrack(() => scroll.gestures);
	});
	const showFocusRing = $derived(focusIdx >= 0 && scroll.gestures === ringDismissedAt);

	let focusEl = $state<HTMLElement | undefined>(undefined);
	// Only handles the already-rendered-window case; the drawer's
	// `ensureSeqVisible(seq)` pages older history until the seq is in `lines`.
	function scrollFocusLineIntoViewLocal() {
		const el = focusEl;
		if (!el) return;
		el.scrollIntoView({ block: 'center', behavior: 'auto' });
	}
	let anchoredTick = -1;
	$effect(() => {
		const a = anchor;
		if (!a || a.tick === anchoredTick) return;
		const idx = a.key === THREAD_START_KEY ? 0 : lines.findIndex((l) => l.key === a.key);
		if (idx < 0 || lines.length === 0) return;
		const needed = lines.length - idx + RENDER_CHUNK;
		if (needed > renderLimit) {
			renderLimit = needed;
			return;
		}
		anchoredTick = a.tick;
		scroll.unstick();
		void tick().then(() =>
			requestAnimationFrame(() => {
				const el = scroll.scroller;
				if (!el) return;
				if (a.key === THREAD_START_KEY) el.scrollTop = 0;
				else
					el.querySelector(`[data-anchor-key="${CSS.escape(a.key)}"]`)?.scrollIntoView({
						block: 'start',
						behavior: 'auto'
					});
			})
		);
	});

	let readKey: string | null = null;
	const soundingKey = $derived.by(() => {
		readKey = sounding === null ? null : spokenLineKey(lines, sounding, readKey);
		return readKey;
	});
	const latestAssistant = $derived(
		drafts.at(-1) ?? lines.findLast((l) => l.role === 'assistant')
	);

	let scrolledToTs = $state<number | null>(null);
	$effect(() => {
		if (focusTs == null) {
			scrolledToTs = null;
			return;
		}
		if (!focusEl || scrolledToTs === focusTs) return;
		scrolledToTs = focusTs;
		requestAnimationFrame(scrollFocusLineIntoViewLocal);
	});
</script>

{#snippet convLine(ln: Line)}
	<ConversationLine
		{ln}
		{archived}
		sessionId={ln.sessionId ?? sessionId}
		pinned={ln.seq !== undefined && pinnedSeqs.has(ln.seq)}
		{onpin}
		onretry={(ts) => stream.retryFailed(ts)}
		{onedit}
		onsaveimage={saveLineImage}
		oncopymarkdown={copyLineMarkdown}
		{forkable}
		{selectMode}
		selectedForFork={ln.messageId ? selected.has(ln.messageId) : false}
		{onforkfrom}
		{onforkafter}
		{ontoggleselect}
		onbookmark={ln.draft ? undefined : onbookmark}
		bookmarked={isBookmarked?.(ln) ?? false}
		pluginActions={pluginActionsFor?.(ln) ?? []}
		{onpluginaction}
		{onquote}
		onspeak={ln.draft ? undefined : onspeak}
		speaking={speakingKey !== null && speakingKey === ln.key}
		aloud={ln.key !== undefined && (ln.key === speakingKey || ln.key === soundingKey)}
		latest={ln === latestAssistant}
	/>
{/snippet}

<div class="conv-wrap">
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div
		class="conv"
		bind:this={scroll.scroller}
		{@attach transcriptFoot}
		onscroll={scroll.onScroll}
		onwheel={scroll.markScrollGesture}
		ontouchmove={scroll.markScrollGesture}
		onpointerdown={scroll.markUserScroll}
		onkeydown={scroll.markScrollGesture}
	>
		{#if isLoading}
			<EmptyState loading />
		{:else if lines.length === 0 && !drafts.length && !writing && stream.perms.length === 0 && !stream.ask && !stream.plan}
			<EmptyState size="inline" title={m.conversation_no_events()} />
		{/if}

		{#if atStart && headHidden.count > 0}
			<div class="older-row">
				<Button pill size="sm" onclick={() => onrevealhead?.(headHidden.categories)}>
					{m.conversation_start_of_conversation()}
					<Text tone="faint">
						{' · '}{m.conversation_hidden_by_filters({ count: headHidden.count })}
					</Text>
				</Button>
			</div>
		{/if}
		{#if hiddenOlder > 0 || canFetchOlder}
			<!-- Lazy render: older lines are mounted on demand so a
			     long transcript opens fast. -->
			<div class="older-row">
				<Button pill size="sm" loading={fetchingOlder} onclick={loadOlder}>
					{m.conversation_load_older({
						count: hiddenOlder > 0 ? Math.min(RENDER_CHUNK, hiddenOlder) : RENDER_CHUNK
					})}
					{#if hiddenOlder > 0}
						<Text tone="faint">{m.conversation_hidden_count({ count: hiddenOlder })}</Text>
					{/if}
				</Button>
			</div>
		{/if}
		{#each rows as ln, i (rowKey(ln))}
			{@const lk = askLineKey(ln, hiddenOlder + i)}
			{@const askOutcome = ln.ask ? asks.outcomes.get(lk) : undefined}
			{#if ln.followup}
				<div data-anchor-key={ln.key}>
					<FollowupMarker mark={ln.followup} onopen={onopengeneration} />
				</div>
			{:else if ln.unreadable}
				<div class="older-row"><Text tone="faint" size="xs">{m.followup_thread_unreadable()}</Text></div>
			{:else if asks.consumed.has(lk)}
				<!-- Folded into its question's answered record. -->
			{:else if ln.ask && askOutcome && askOutcome.kind !== 'none'}
				<AskQuestionCard questions={ln.ask} interactive={false} outcome={askOutcome} onsubmit={() => {}} />
			{:else if ln.ask && stream.isDupeOfLiveAsk(ln.ask)}
				<!-- Suppressed: same question is rendered live below. -->
			{:else if ln.ask && (asks.settled.has(lk) || archived)}
				<AskQuestionCard questions={ln.ask} interactive={false} outcome={{ kind: 'none' }} onsubmit={() => {}} />
			{:else if ln.ask}
				<AskQuestionCard
					questions={ln.ask}
					interactive={!archived && !stream.answering && !stream.ask}
					onsubmit={(t, p) => stream.answerQuestion(t, p, ln.ask)}
				/>
			{:else if ln.plan && stream.plan}
				<!-- Suppressed: a live plan prompt is rendered below. -->
			{:else if ln.plan}
				<PlanCard
					plan={ln.plan}
					{scope}
					interactive={i === visibleLines.length - 1 && !archived && !stream.answering && !stream.plan}
					onsubmit={(t, p) => stream.answerPlan(t, p)}
				/>
			{:else if ln.todos && (stream.todos || ln.key !== latestTodoKey)}
				<!-- Superseded: only the newest task list renders, so a 20-update
				     turn produces one card and not twenty. -->
			{:else if ln.todos}
				<TodoCard todos={ln.todos} />
			{:else if ln.role === 'reset' || ln.role === 'compact'}
				<BoundaryLine {ln} />
			{:else if ln.role === 'summary' && ln.summary}
				<!-- No assistant bubble to hang this turn summary on; it still shows,
				     as a bare footer. -->
				<TurnSummaryFooter summary={ln.summary} />
			{:else if hiddenOlder + i === focusIdx}
				<!-- The searched-for message: wrapped rather than styled in place so
				     ConversationLine stays untouched. -->
				<div class="focus-wrap" class:line-focus={showFocusRing} bind:this={focusEl}>
					{@render convLine(ln)}
				</div>
			{:else}
				{@render convLine(ln)}
			{/if}
		{/each}

		{#if writing && !isLoading}
			<div class="writing" role="status" data-journey="voice-writing" {@attach followTail}>
				<MessageBubble role="user" html={m.conversation_voice_writing()} />
			</div>
		{/if}
		{#if tail && !isLoading}
			<div class="conv-tail" {@attach followTail}>{@render tail()}</div>
		{/if}

		{#if promptsDocked}
			{#if stream.todos}<TodoCard todos={stream.todos} />{/if}
		{:else}
			<LivePrompts
				{stream}
				{lines}
				{archived}
				{askPreambleHtml}
				{planPreambleHtml}
				{onrespondperm}
				{onopenterminal}
				{scope}
			/>
		{/if}
	</div>

	<MessageSelection scroller={scroll.scroller} {sessionId} {onreply} />

	{#if !scroll.stuck}
		<div class="jump-anchor">
			<Button pill size="sm" onclick={scroll.jumpToBottom} aria-label={m.conversation_jump_to_bottom()}>
				{m.conversation_jump_to_latest()}
			</Button>
		</div>
	{/if}
</div>

<style>
	/* Positioning context for the jump-pill so it anchors to the bottom of the
	   chat display area, never overlapping the (growable) composer. */
	.conv-wrap {
		position: relative;
		flex: 1;
		display: flex;
		flex-direction: column;
		min-height: 0;
		/* Keep vertical scroll native; we handle horizontal swipes. */
		touch-action: pan-y;
	}
	/* The containing block of every positioned descendant, so none escapes the
	   scroller and stretches the panel around it. */
	.conv {
		position: relative;
		flex: 1;
		overflow-y: auto;
		overflow-x: hidden;
		/* Keep the chat's scroll inside the pane: without this, hitting
		   the top/bottom of a long log chains the swipe to the page behind. */
		overscroll-behavior: contain;
		-webkit-overflow-scrolling: touch;
		padding: var(--sp-3) var(--sp-3) calc(var(--sp-3) + var(--voice-stop-room, 0px) + var(--voice-elsewhere-room, 0px));
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
	}
	/* The searched-for message, opened from a search hit. A ring on a wrapper
	   (ConversationLine is owned elsewhere) so the *message* is findable even
	   when the term also matches a dozen other lines. */
	.focus-wrap {
		display: flex;
		flex-direction: column;
		max-width: 100%;
		border-radius: var(--r-md);
		transition: box-shadow 160ms var(--ease), background 160ms var(--ease);
	}
	.focus-wrap.line-focus {
		box-shadow: 0 0 0 2px var(--accent);
		background: color-mix(in srgb, var(--accent) 10%, transparent);
	}
	@media (prefers-reduced-motion: reduce) {
		.focus-wrap {
			transition: none;
		}
	}
	.writing {
		display: flex;
		flex-direction: column;
		opacity: 0.6;
	}
	.conv-tail {
		display: flex;
		flex-direction: column;
		min-width: 0;
	}
	.conv-tail:empty {
		display: none;
	}
	.older-row {
		display: flex;
		justify-content: center;
	}
	/* Anchored to the bottom of the chat display area (inside .conv-wrap), so the
	   pill never collides with the composer as the textarea grows. */
	.jump-anchor {
		position: absolute;
		left: 50%;
		transform: translateX(-50%);
		bottom: var(--sp-3);
		z-index: 3;
		border-radius: var(--r-pill);
		box-shadow: var(--shadow-md);
	}
</style>
