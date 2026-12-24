<script lang="ts">
	// A single rendered conversation message. Pure presentation: the meta row
	// (role badge, tool name, time, delivery state, actions), the bubble and the
	// footers, delegating retry/edit/save/copy to callbacks.
	import { Badge, Checkbox, Icon, Link, Tooltip } from '@dorsk/tsumikit';
	import ContextBlock from './ContextBlock.svelte';
	import HarnessCommandCard from './HarnessCommandCard.svelte';
	import LineActions from './LineActions.svelte';
	import LineDelivery from './LineDelivery.svelte';
	import LineFooter from './LineFooter.svelte';
	import MessageBubble from './MessageBubble.svelte';
	import VoiceNote from './VoiceNote.svelte';
	import VoiceMessage from './VoiceMessage.svelte';
	import MarkerBody from './MarkerBody.svelte';
	import TaskNotificationCard from './TaskNotificationCard.svelte';
	import ThinkingBubble from './ThinkingBubble.svelte';
	import TurnSummaryFooter from './TurnSummaryFooter.svelte';
	import UserAttachments from './UserAttachments.svelte';
	import { hasFeature } from '#lib/features.svelte.ts';
	import PluginMessageActions from '#lib/components/molecules/PluginMessageActions.svelte';
	import type { PluginActionButton } from '#lib/plugins/types.ts';
	import type { Line } from './types';
	import { fullTime, isoTime, shortTime } from './lineTime';
	import { m } from '#lib/paraglide/messages.js';
	import { settings } from '#lib/settings.svelte.ts';
	import { sessionHref } from '#lib/sessionFailureToast.ts';
	import { renderImageMarkers } from '#lib/markdown.ts';
	import { renderResultImages } from '#lib/resultImages.ts';
	import type { Attachment } from 'svelte/attachments';

	let {
		ln,
		archived,
		sessionId = null,
		onretry,
		onedit,
		onsaveimage,
		oncopymarkdown,
		forkable = false,
		selectMode = false,
		selectedForFork = false,
		ontoggleselect,
		pinned = false,
		onpin,
		onbookmark,
		bookmarked = false,
		pluginActions = [],
		onpluginaction,
		onquote,
		onspeak,
		speaking = false,
		aloud = false,
		latest = false
	}: {
		ln: Line;
		archived: boolean;
		/** Fallback owner of this line's uploads: Claude's own copy of the turn
		 * carries the filenames but not the staged path the session id is scraped
		 * from, so without this the thumbnail can never resolve. */
		sessionId?: string | null;
		onretry: (ts: number) => void;
		onedit: (text: string, ts: number) => void;
		onsaveimage: (from: Element, ln: Line) => void;
		oncopymarkdown: (ln: Line) => void;
		// Subset-fork affordances: only assistant lines carry the
		// `messageId` anchor shared by the line and the on-disk transcript.
		forkable?: boolean;
		selectMode?: boolean;
		selectedForFork?: boolean;
		onforkfrom?: (messageId: string) => void;
		onforkafter?: (messageId: string) => void;
		ontoggleselect?: (messageId: string) => void;
		pinned?: boolean;
		/** Toggle the pin on this line; omit to hide the action. */
		onpin?: (ln: Line) => void;
		/** Save this message to the cross-session bookmarks collection;
		 * omit to hide the action. */
		onbookmark?: (ln: Line) => void;
		bookmarked?: boolean;
		/** Buttons runtime plugins contribute to this (assistant) line. */
		pluginActions?: PluginActionButton[];
		onpluginaction?: (a: PluginActionButton) => void;
		/** Quote this line into the composer; omit to hide the action. */
		onquote?: (ln: Line, selection: string | null) => void;
		/** Read an assistant line aloud; omit to hide the action. */
		onspeak?: (ln: Line) => void;
		speaking?: boolean;
		/** This message is being read, by its own button or by live voice. */
		aloud?: boolean;
		/** The newest assistant message: never folded. */
		latest?: boolean;
	} = $props();

	const IMAGE_RESULT_TOOL = /(^|[_.])Cctui(Agent|Send)$/;

	// An archived session has no composer to quote into.
	const quotable = $derived(
		!!onquote &&
			!archived &&
			!selectMode &&
			ln.role !== 'thinking' &&
			ln.role !== 'marker' &&
			ln.role !== 'context'
	);

	const contextLabel = $derived(
		ln.context?.kind === 'previous-conversation'
			? m.conversation_injected_previous()
			: m.conversation_injected_session()
	);

	// An optimistic user echo carries a synthetic `maxSeq + 1` seq that no server
	// row backs, so it must not be pinnable until the send is confirmed.
	const pinnable = $derived(
		!!onpin && typeof ln.seq === 'number' && !ln.pending && !ln.failed
	);

	// A prompt still sitting in Claude's queue has no delivered turn to absorb
	// it yet, which is what `queuedAt` marks.
	const queueWaiting = $derived(!!ln.queued && ln.queuedAt === undefined && !ln.cancelled);

	const uploadRefs = $derived(
		ln.uploads ? { ...ln.uploads, sessionId: ln.uploads.sessionId ?? sessionId } : null
	);

	// These results render as code, so the images they carry go below the block.
	const resultImages = $derived(
		ln.role === 'result' && sessionId
			? renderResultImages(ln.images ?? [], sessionId) +
					(ln.text && IMAGE_RESULT_TOOL.test(ln.tool ?? '')
						? renderImageMarkers(ln.text, sessionId)
						: '')
			: ''
	);

	// A tapped long message scrolled past its action row gets a floating copy
	// of the actions, pinned inside the message's own bounds.
	let focused = $state(false);
	let rowHidden = $state(false);
	const watchRow: Attachment<HTMLElement> = (node) => {
		if (typeof IntersectionObserver === 'undefined') return;
		const io = new IntersectionObserver(([e]) => (rowHidden = !e.isIntersecting));
		io.observe(node);
		return () => {
			io.disconnect();
			rowHidden = false;
		};
	};
	function focusOut(e: FocusEvent) {
		const line = e.currentTarget as HTMLElement;
		if (!line.contains(e.relatedTarget as Node | null)) focused = false;
	}

	const forkAnchor = $derived(
		forkable && ln.role === 'assistant' && ln.messageId ? ln.messageId : null
	);
</script>

{#snippet actions()}
	<LineActions
		{ln}
		{pinnable}
		{pinned}
		{onpin}
		{onsaveimage}
		{oncopymarkdown}
		{onbookmark}
		{bookmarked}
		onquote={quotable ? onquote : undefined}
		onspeak={ln.role === 'assistant' && ln.text ? onspeak : undefined}
		{speaking}
	/>
{/snippet}

<div
	class="line {ln.role}"
	class:tinted={settings.roleTintedBackground}
	class:pinned
	class:bookmarked
	class:aloud
	data-seq={ln.seq}
	data-journey="line"
	data-journey-key={ln.role}
	tabindex="-1"
	class:mcp={ln.mcp}
	class:pending={ln.pending}
	class:failed={!!ln.failed}
	class:queued={queueWaiting}
	class:cancelled={ln.cancelled}
	class:blocked={!!ln.toolBlock}
	onfocusin={() => (focused = true)}
	onfocusout={focusOut}
>
	<div class="lmeta row" {@attach focused ? watchRow : null}>
		{#if selectMode && forkAnchor}
			<span class="fork-check" title={m.fork_select_message_title()}>
				<Checkbox
					checked={selectedForFork}
					label={m.fork_select_message_aria()}
					labelHidden
					onchange={() => ontoggleselect?.(forkAnchor)}
				/>
			</span>
		{/if}
		{#if ln.role === 'assistant' && ln.turn !== undefined}
			<Tooltip text={`turn ${ln.turn}`}>
				{#snippet trigger()}<span class="role">{ln.role}</span>{/snippet}
			</Tooltip>
		{:else if ln.context}
			<span class="role">{contextLabel}</span>
		{:else if ln.voice}
			<span class="role">{m.voice_live_toggle()}</span>
		{:else if ln.inbox !== undefined}
			<span class="role">{m.conversation_inbox_batch_badge()}</span>
			<span class="who">· {m.conversation_inbox_batch_count({ count: ln.inbox })}</span>
		{:else}
			<span class="role">{ln.mcp ? 'mcp' : ln.role}</span>
		{/if}
		{#if aloud}
			<span class="reading" data-testid="line-reading"><Icon name="audio-lines" size={12} />{m.voice_line_reading()}</span>
		{/if}
		{#if ln.dictated}
			<span
				class="dictated"
				role="img"
				aria-label={m.voice_user_dictated()}
				title={m.voice_user_dictated()}><Icon name="mic" size={12} /></span
			>
		{/if}
		{#if ln.context?.session}
			<span class="who context-from" title={ln.context.session}>
				·
				{#if ln.context.sessionId}
					<Link href={sessionHref(ln.context.sessionId)} title={m.conversation_injected_open_session()}
						>{ln.context.session}</Link
					>
				{:else}
					{ln.context.session}
				{/if}
			</span>
		{/if}
		{#if ln.role === 'tool' || ln.role === 'result'}
			<span class="who tool-name">{ln.tool ?? 'tool'}</span>
		{/if}
		{#if ln.role === 'peer' && ln.peerRoom}
			<Badge size="xs" color="var(--bc)">{m.rooms_line_from_room({ room: ln.peerRoom })}</Badge>
		{/if}
		{#if ln.role === 'peer' && ln.peerRemote}
			<Badge size="xs" color="var(--bc)" title={m.cctuiverse_external_title()}>{m.cctuiverse_external_badge()}</Badge>
		{/if}
		{#if ln.role === 'peer' && ln.peerFrom}
			<span class="who peer-from" title={ln.peerFrom}>· {ln.peerFrom}</span>
		{/if}
		<time class="ts" class:marker-ts={ln.role === 'marker'} datetime={isoTime(ln.ts)} title={fullTime(ln.ts)}
			>{shortTime(ln.ts)}</time
		>
		<LineDelivery {ln} {archived} {queueWaiting} {onretry} {onedit} />
		{#if bookmarked}
			<span class="bm-mark">
				<Link href="/bookmarks" tone="inherit" underline="none" title={m.bookmarks_line_saved_title()} aria-label={m.bookmarks_line_saved_title()}
					><Icon name="bookmark" size={14} filled /></Link
				>
			</span>
		{/if}
		<span class="acts" class:keep={speaking}>
			{@render actions()}
		</span>
	</div>
	{#if focused && rowHidden}
		<div class="float-rail">
			<div class="float-acts" data-testid="float-line-actions">
				{@render actions()}
			</div>
		</div>
	{/if}
	{#if ln.role === 'thinking'}
		<ThinkingBubble html={ln.html} redacted={ln.redacted} noReply={ln.noReply} />
	{:else if ln.toolBlock}
		<div class="bubble tool-block" role="note">
			{m.conversation_tool_call_blocked({ tool: ln.toolBlock.tool, rule: ln.toolBlock.term })}
		</div>
	{:else if ln.context}
		<ContextBlock html={ln.html} text={ln.text} />
	{:else if ln.role === 'marker'}
		<MarkerBody texts={ln.markerTexts ?? [ln.text ?? '']} />
	{:else if ln.notification}
		<TaskNotificationCard note={ln.notification} />
	{:else if ln.command}
		<HarnessCommandCard command={ln.command} />
	{:else if ln.voiceNoteId && sessionId && hasFeature('voice')}
		<VoiceNote {sessionId} noteId={ln.voiceNoteId} text={ln.text ?? ''} ts={ln.ts} />
	{:else if ln.voice}
		<VoiceMessage
			html={ln.html}
			text={ln.text}
			tinted={settings.roleTintedBackground}
			pending={ln.pending}
			queued={queueWaiting}
			failed={!!ln.failed}
			cancelled={ln.cancelled}
		/>
	{:else}
		<MessageBubble
			role={ln.role}
			mcp={ln.mcp}
			html={ln.html}
			htmlCode={ln.htmlCode}
			text={ln.text}
			tinted={settings.roleTintedBackground}
			pending={ln.pending}
			queued={queueWaiting}
			failed={!!ln.failed}
			cancelled={ln.cancelled}
			degraded={ln.degraded}
			unclamped={latest}
		/>
		{#if resultImages}
			<div class="result-images">{@html resultImages}</div>
		{/if}
	{/if}
	{#if pluginActions.length && onpluginaction && hasFeature('plugins')}
		<PluginMessageActions actions={pluginActions} onopen={onpluginaction} />
	{/if}
	{#if uploadRefs && (uploadRefs.names.length || uploadRefs.unnamedImages) && hasFeature('uploads')}
		<UserAttachments refs={uploadRefs} ts={ln.ts} {archived} />
	{/if}
	{#if ln.summary}
		<TurnSummaryFooter summary={ln.summary} />
	{/if}
	<LineFooter {ln} />
</div>

<style>
	.line {
		display: flex;
		flex-direction: column;
		gap: 2px;
		max-width: 100%;
		--bc: var(--text-muted);
	}
	.line.user {
		--bc: var(--role-user);
	}
	.line.assistant {
		--bc: var(--role-assistant);
	}
	.line.thinking {
		--bc: var(--role-thinking);
	}
	.line.system {
		--bc: var(--role-system);
	}
	.line.peer {
		--bc: var(--role-peer);
	}
	.line.poll {
		--bc: var(--role-poll);
	}
	.line.context {
		--bc: var(--role-context);
	}
	.line.marker {
		--bc: var(--text-faint);
	}
	.line.blocked {
		--bc: var(--danger);
	}
	.line.tool,
	.line.result {
		--bc: var(--role-tool);
	}
	.line.mcp {
		--bc: var(--role-mcp);
	}
	.lmeta {
		gap: var(--sp-2);
		font-size: var(--fs-xs);
		color: var(--text-faint);
	}
	.line:focus {
		outline: none;
	}
	.acts {
		flex: none;
		margin-left: auto;
		display: inline-flex;
	}
	.bm-mark {
		flex: none;
		margin-left: auto;
		display: inline-flex;
		color: var(--role-assistant);
	}
	.bm-mark + .acts {
		margin-left: 0;
	}
	/* Touch has no hover: a tap focuses the line, which reveals only its own actions. */
	@media (hover: hover) {
		.line:not(:hover, :focus-within) .acts:not(.keep) {
			opacity: 0;
		}
	}
	@media (hover: none) {
		.line:not(:focus-within) .acts:not(.keep) {
			display: none;
		}
	}
	/* Zero-height and sticky: the bubble rides the top of the scroller only
	   while the message is under it, and never shifts the layout. */
	.float-rail {
		display: none;
		position: sticky;
		top: var(--sp-2);
		z-index: 3;
		height: 0;
		margin-bottom: -2px;
		pointer-events: none;
	}
	@media (hover: none) {
		.float-rail {
			display: block;
		}
	}
	.float-acts {
		position: absolute;
		top: 0;
		right: 0;
		display: inline-flex;
		/* Room for the first icon's coarse-pointer hit slab, which grows
		   towards inline-start. */
		padding: 2px var(--sp-2) 2px var(--sp-5);
		border: 1px solid var(--border-strong);
		border-radius: var(--r-pill);
		background: var(--bg-elevated);
		box-shadow: var(--shadow-md);
		pointer-events: auto;
	}
	.fork-check {
		display: inline-flex;
		align-items: center;
	}
	.reading {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1);
		color: var(--bc);
	}
	.line.aloud {
		position: relative;
	}
	/* In the margin, clear of the name and of the bubble's own edge. */
	.line.aloud::before {
		content: '';
		position: absolute;
		inset-block: var(--sp-0-5);
		left: calc(-1 * var(--sp-2));
		width: 3px;
		border-radius: var(--r-pill);
		background: var(--bc);
	}
	.dictated {
		display: inline-flex;
		opacity: 0.75;
	}
	.role {
		flex: none;
		text-transform: uppercase;
		letter-spacing: 0.06em;
		font-size: var(--fs-2xs);
		font-weight: var(--fw-medium);
		color: color-mix(in srgb, var(--bc) 60%, var(--text-faint));
	}
	.who {
		text-transform: uppercase;
		letter-spacing: 0.04em;
		font-weight: var(--fw-medium);
	}
	.peer-from {
		font-variant-numeric: tabular-nums;
		color: var(--role-peer);
		text-transform: none;
		letter-spacing: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		max-width: 40%;
	}
	.context-from {
		font-variant-numeric: tabular-nums;
		color: var(--role-context);
		text-transform: none;
		letter-spacing: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		max-width: 40%;
	}
	.tool-name {
		font-family: var(--font-mono);
		color: var(--text);
		font-weight: var(--fw-semibold);
		text-transform: none;
		letter-spacing: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		flex: 0 1 auto;
		min-width: 0;
	}
	.ts {
		flex: none;
		white-space: nowrap;
		font-variant-numeric: tabular-nums;
		color: var(--text-faint);
	}
	/* Pinned line marker: a warm rail down its left edge. */
	.line.pinned {
		border-left: 2px solid var(--warn);
		padding-left: var(--sp-2);
		margin-left: calc(-1 * var(--sp-2));
	}
	/* Harness bookkeeping (permission-mode flips, worktree/title updates) —
	   deliberately the quietest bubble in the log. */
	.line.marker .bubble {
		background: none;
		color: var(--text-faint);
		font-size: var(--fs-xs);
	}
	.line.marker .bubble.tool-block {
		background: color-mix(in srgb, var(--danger) 12%, var(--bg-elevated));
		border-color: color-mix(in srgb, var(--danger) 50%, transparent);
		color: var(--text);
		font-size: var(--fs-sm);
	}
	/* The marker timestamp shows only on hover so a burst of them cannot
	   dominate the log. */
	.line.marker .marker-ts {
		visibility: hidden;
	}
	.line.marker:hover .marker-ts,
	.line.marker:focus-within .marker-ts {
		visibility: visible;
	}
</style>
