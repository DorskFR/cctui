<script lang="ts">
	import type { Snippet } from 'svelte';
	import { Badge, Button, Icon, Text, type IconName } from '@dorsk/tsumikit';
	import type { OutcomeStatus } from '@bindings/OutcomeStatus';
	import type { SessionOutcome } from '@bindings/SessionOutcome';
	import { outcomeAtTail, outcomeTone } from '#lib/outcome.ts';
	import OutcomeDetails from './OutcomeDetails.svelte';
	import SessionEventsPanel from './SessionEventsPanel.svelte';
	import { now as clockNow } from '#lib/clock.svelte.ts';
	import type { ConversationStream } from './stream.svelte';
	import { formatElapsed } from './activity';
	import { openPromptCount } from './openPrompts';
	import { UndoClock } from './undoClock.svelte';
	import type { Line } from './types';
	import { m } from '#lib/paraglide/messages.js';

	let {
		stream,
		sessionId,
		archived = false,
		needsInput = false,
		waitingSince = null,
		outcome = null,
		lines = [],
		prompts,
		needsYouOpen = $bindable(false)
	}: {
		stream: ConversationStream;
		/** Whose events the resting line opens; without it the line is plain text. */
		sessionId?: string;
		archived?: boolean;
		needsInput?: boolean;
		waitingSince?: number | null;
		outcome?: SessionOutcome | null;
		lines?: readonly { role: string; text?: string; ts: number }[];
		/** Everything that waits for the user, opened above this line. */
		prompts?: Snippet;
		needsYouOpen?: boolean;
	} = $props();

	const uid = $props.id();
	const detailsId = `${uid}-details`;
	const needsYouId = `${uid}-needs-you`;
	const eventsId = `${uid}-events`;

	const openCount = $derived(prompts && !archived ? openPromptCount(stream, lines as Line[]) : 0);

	// The agent is blocked on the user while an ask/plan/permission is pending —
	// same gating the inline spinner this replaces used.
	const active = $derived(
		stream.working && !archived && !stream.ask && !stream.plan && stream.perms.length === 0
	);

	const waiting = $derived(!active && needsInput);

	/** Waiting without an item of its own: what it asked for is in its outcome. */
	const asked = $derived(
		waiting && openCount === 0 && outcome?.status === 'needs_input' ? outcome : null
	);
	/** The last item was answered here: its Undo stays in sight. */
	const undo = new UndoClock(() => stream.userActions);
	const undoing = $derived(!!prompts && needsYouOpen && undo.ids.size > 0);
	const openable = $derived(openCount > 0 || !!asked || undoing);
	$effect(() => {
		if (!openable) needsYouOpen = false;
	});

	const shown = $derived(
		!active &&
			!waiting &&
			!stream.working &&
			!stream.ask &&
			!stream.plan &&
			stream.perms.length === 0 &&
			!!outcome &&
			outcome.source !== 'inferred' &&
			outcomeAtTail(outcome, lines)
			? outcome
			: null
	);
	const resting = $derived(!active && !shown && !openable && !!sessionId);
	let eventsFor = $state<string | null>(null);
	const eventsOpen = $derived(!!sessionId && eventsFor === sessionId && (resting || !!shown));
	const LABEL: Record<OutcomeStatus, () => string> = {
		result: m.outcome_status_result,
		needs_input: m.outcome_status_needs_input,
		failed: m.outcome_status_failed,
		ended_without_outcome: m.outcome_status_ended_without_outcome
	};
	const ICON: Record<OutcomeStatus, IconName> = {
		result: 'check',
		needs_input: 'alert-circle',
		failed: 'x',
		ended_without_outcome: 'minus'
	};
	const tone = $derived(shown ? outcomeTone(shown.status) : 'neutral');
	let openId = $state<string | null>(null);
	const detailsOpen = $derived(!!shown && openId === shown.id);

	// Ticks only while something is counting, so an idle drawer costs no timer.
	const now = $derived(
		active ? clockNow(1_000) : waiting && waitingSince !== null ? clockNow(60_000) : Date.now()
	);
	/** Beside the button that says who waits for what. */
	const idleSince = $derived(
		waitingSince === null
			? m.conversation_activity_idle()
			: m.conversation_activity_idle_age({ age: waitAge(now - waitingSince) })
	);
	const idleLabel = $derived(
		!waiting
			? m.conversation_activity_idle()
			: openable
				? idleSince
				: waitingSince === null
					? m.conversation_activity_waiting()
					: m.conversation_activity_waiting_age({ age: waitAge(now - waitingSince) })
	);

	function waitAge(ms: number): string {
		const mins = Math.max(0, Math.floor(ms / 60_000));
		return mins < 1 ? '<1m' : mins < 60 ? `${mins}m` : `${Math.floor(mins / 60)}h ${mins % 60}m`;
	}

	const tool = $derived(active ? stream.currentTool : null);
	const progress = $derived(stream.todoProgress);
	// Priority: the in_progress task's gerund, else the running tool, else the
	// last assistant line — so the banner is never blank mid-turn.
	const status = $derived(
		progress?.inProgress?.activeForm ?? tool?.tool ?? stream.lastAssistantLine ?? m.conversation_working()
	);
	const turnElapsed = $derived(stream.turnStartedAt === null ? null : formatElapsed(now - stream.turnStartedAt));
	const toolElapsed = $derived(tool ? formatElapsed(now - tool.startedAt) : null);
	const tokens = $derived(stream.turnTokensIn + stream.turnTokensOut);
</script>

{#snippet openerLabel()}
	{#if needsYouOpen}
		{m.outcome_hide()}
	{:else}
		{m.conversation_activity_waiting()}{#if openCount > 0}&nbsp;<Badge tone="warn" size="xs">{openCount}</Badge>{/if}
	{/if}
{/snippet}

{#snippet opener()}
	<Button
		variant="link"
		size="sm"
		aria-expanded={needsYouOpen}
		aria-controls={needsYouId}
		data-testid="needs-you-toggle"
		onclick={() => (needsYouOpen = !needsYouOpen)}
	>
		{@render openerLabel()}
	</Button>
{/snippet}

{#snippet eventsButton(text: string)}
	<Button
		variant="link"
		size="sm"
		style="padding:var(--hit-up,0px) var(--hit-side,0px) var(--hit-down,0px) 0;margin:calc(-1 * var(--hit-up,0px)) 0 calc(-1 * var(--hit-down,0px)) 0;min-height:0;gap:var(--sp-1);color:inherit;font-size:inherit;font-weight:inherit;line-height:inherit"
		aria-expanded={eventsOpen}
		aria-controls={eventsId}
		title={m.events_panel_heading()}
		data-testid="events-toggle"
		onclick={() => (eventsFor = eventsOpen ? null : (sessionId ?? null))}
	>
		{text}<Icon name={eventsOpen ? 'chevron-down' : 'chevron-right'} size={12} style="margin:0" />
	</Button>
{/snippet}

{#snippet line()}
	<span class="dot" class:spin={active} aria-hidden="true"></span>
	{#if resting}
		<span class="opener plain">{@render eventsButton(idleLabel)}</span>
	{:else}
		<span class="status" title={active ? status : undefined}>
			{active ? status : idleLabel}
		</span>
	{/if}
	{#if active}
		<span class="meta">
			{#if turnElapsed}<span>{turnElapsed}</span>{/if}
			{#if tokens > 0}<span>↓{stream.turnTokensIn} ↑{stream.turnTokensOut}</span>{/if}
			{#if progress}<span>{progress.done}/{progress.total}</span>{/if}
		</span>
	{/if}
{/snippet}

{#if !archived}
	{#if shown && detailsOpen}
		<OutcomeDetails outcome={shown} {lines} id={detailsId} />
	{/if}
	{#if eventsOpen && sessionId}
		<SessionEventsPanel {sessionId} id={eventsId} />
	{/if}
	{#if openable && needsYouOpen}
		{#if openCount > 0 || undoing}
			<div class="needs-you" id={needsYouId} data-testid="needs-you-dock">{@render prompts?.()}</div>
		{:else if asked}
			<OutcomeDetails outcome={asked} {lines} id={needsYouId} />
		{/if}
	{/if}
	<div
		class="activity"
		class:idle={!active && !waiting && !shown}
		class:has-outcome={!!shown}
		class:waiting
		role="status"
		aria-live="polite"
		data-journey="activity"
		data-journey-key={active ? 'live' : waiting ? 'waiting' : shown ? 'outcome' : 'idle'}
	>
		{#if shown}
			<div class="row outcome" data-testid="outcome-status" data-tone={tone}>
				<Icon name={ICON[shown.status]} tone={tone === 'neutral' ? undefined : tone} />
				{#if sessionId}
					<span class="opener plain strong" data-tone={tone}>{@render eventsButton(LABEL[shown.status]())}</span>
				{:else}
					<Text weight="semibold" tone={tone === 'neutral' ? 'default' : tone} nowrap>{LABEL[shown.status]()}</Text>
				{/if}
				<span class="sep" aria-hidden="true">·</span>
				<Text truncate grow tone="default" title={shown.headline}>{shown.headline}</Text>
				<Button
					variant="link"
					size="sm"
					aria-expanded={detailsOpen}
					aria-controls={detailsId}
					onclick={() => (openId = detailsOpen ? null : (shown?.id ?? null))}
					>{detailsOpen ? m.outcome_hide() : m.outcome_details()}</Button
				>
				{#if openable}<span class="opener">{@render opener()}</span>{/if}
			</div>
		{:else}
			<div class="row" class:openable={openable || resting}>
				{@render line()}
				{#if openable}<span class="opener">{@render opener()}</span>{/if}
			</div>
		{/if}
		{#if tool && tool.summary}
			<div class="row sub">
				<span class="branch" aria-hidden="true">└</span>
				<span class="status" title={tool.summary}>{tool.summary}</span>
				{#if toolElapsed}<span class="meta"><span>{toolElapsed}</span></span>{/if}
			</div>
		{/if}
	</div>
{/if}

<style>
	/* `flex: none` + the per-span truncation below is what keeps a long command
	   or activeForm from growing the banner and pushing the composer. */
	.activity {
		container-type: inline-size;
		flex: none;
		display: flex;
		flex-direction: column;
		gap: 1px;
		padding: var(--sp-1) var(--sp-2);
		border-top: 1px solid var(--border-subtle, var(--border));
		font-size: var(--fs-xs);
		color: var(--text-muted);
		overflow-x: clip;
		overflow-y: visible;
	}
	.activity.idle {
		color: var(--text-faint);
	}
	.activity.waiting {
		color: var(--warn);
	}
	.activity.has-outcome {
		color: var(--text);
	}
	.row.outcome {
		align-items: center;
	}
	.needs-you {
		flex: none;
		max-height: min(50dvh, 26rem);
		overflow-y: auto;
		overscroll-behavior: contain;
		padding: var(--sp-1) var(--sp-2);
		border-top: 1px solid var(--border-subtle, var(--border));
		background: var(--bg-elevated);
	}
	.row.openable {
		align-items: center;
	}
	/* As high as the row, not only as its letters. */
	.opener {
		flex: none;
		display: flex;
		align-self: stretch;
		align-items: stretch;
		margin-block: calc(-1 * var(--sp-1));
	}
	/* Looks like the plain word it replaces; only the arrow is new. */
	.opener.plain {
		position: relative;
		z-index: 1;
		margin-block: 0;
	}
	.opener.strong {
		font-weight: var(--fw-semibold);
	}
	.opener.strong[data-tone='warn'] {
		color: var(--warn);
	}
	.opener.strong[data-tone='danger'] {
		color: var(--danger);
	}
	@media (pointer: coarse) {
		.opener:not(.plain) {
			min-height: 44px;
		}
		/* The touch area reaches past the bar, up over the transcript's edge and
		   down into the composer's padding; the bar is drawn as before. */
		.opener.plain {
			--hit-up: 20px;
			--hit-down: 6px;
		}
		.opener.plain:not(.strong) {
			--hit-side: 8px;
		}
	}
	.sep {
		flex: none;
		color: var(--text-faint);
	}
	.waiting .dot {
		background: var(--warn);
	}
	.row {
		display: flex;
		align-items: baseline;
		gap: var(--sp-2);
		min-width: 0;
		max-width: 100%;
	}
	.status {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.sub .status {
		font-family: var(--font-mono, monospace);
		color: var(--text-faint);
	}
	.meta {
		flex: none;
		display: flex;
		gap: var(--sp-2);
		color: var(--text-faint);
		font-variant-numeric: tabular-nums;
		white-space: nowrap;
	}
	.branch {
		flex: none;
		color: var(--text-faint);
	}
	.dot {
		flex: none;
		width: 6px;
		height: 6px;
		border-radius: 50%;
		background: var(--text-faint);
	}
	.dot.spin {
		background: var(--accent, var(--text));
		animation: pulse 1.2s ease-in-out infinite;
	}
	@keyframes pulse {
		0%,
		100% {
			opacity: 0.35;
		}
		50% {
			opacity: 1;
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.dot.spin {
			animation: none;
		}
	}
</style>
