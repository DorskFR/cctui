<script lang="ts">
	import type { Snippet } from 'svelte';
	import { Badge, Button, Icon, Text, type IconName } from '@dorsk/tsumikit';
	import type { OutcomeStatus } from '@bindings/OutcomeStatus';
	import type { SessionOutcome } from '@bindings/SessionOutcome';
	import { outcomeAtTail, outcomeTone } from '#lib/outcome.ts';
	import OutcomeDetails from './OutcomeDetails.svelte';
	import { now as clockNow } from '#lib/clock.svelte.ts';
	import type { ConversationStream } from './stream.svelte';
	import { formatElapsed } from './activity';
	import { openPromptCount } from './openPrompts';
	import type { Line } from './types';
	import { m } from '#lib/paraglide/messages.js';

	let {
		stream,
		archived = false,
		needsInput = false,
		waitingSince = null,
		outcome = null,
		lines = [],
		prompts,
		needsYouOpen = $bindable(false)
	}: {
		stream: ConversationStream;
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
	const openable = $derived(openCount > 0 || !!asked);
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
	const idleLabel = $derived(
		!waiting
			? m.conversation_activity_idle()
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
		{m.needs_you_show()}{#if openCount > 0}&nbsp;<Badge tone="warn" size="xs">{openCount}</Badge>{/if}
	{/if}
{/snippet}

{#snippet opener(whole: boolean)}
	<Button
		variant={whole ? 'ghost' : 'link'}
		size="sm"
		block={whole}
		style={whole ? 'padding-inline:0;font-size:inherit;font-weight:inherit;color:inherit;text-align:start' : undefined}
		aria-expanded={needsYouOpen}
		aria-controls={needsYouId}
		data-testid="needs-you-toggle"
		onclick={() => (needsYouOpen = !needsYouOpen)}
	>
		{#if whole}
			<span class="row openable">
				{@render line()}
				<span class="opener">{@render openerLabel()}</span>
			</span>
		{:else}
			{@render openerLabel()}
		{/if}
	</Button>
{/snippet}

{#snippet line()}
	<span class="dot" class:spin={active} aria-hidden="true"></span>
	<span class="status" title={active ? status : undefined}>
		{active ? status : idleLabel}
	</span>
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
	{#if openable && needsYouOpen}
		{#if openCount > 0}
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
				<Text weight="semibold" tone={tone === 'neutral' ? 'default' : tone} nowrap>{LABEL[shown.status]()}</Text>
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
				{#if openable}{@render opener(false)}{/if}
			</div>
		{:else if openable}
			{@render opener(true)}
		{:else}
			<div class="row">{@render line()}</div>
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
		overflow: hidden;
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
	/* The kit button centres its label; this one is as wide as the line. */
	.row.openable {
		width: 100cqi;
		/* Room for the tails of g and y, which the truncated text would cut. */
		line-height: var(--lh-normal, 1.5);
		align-items: center;
	}
	.opener {
		flex: none;
		display: inline-flex;
		align-items: center;
		color: var(--accent-text, var(--accent));
		font-weight: var(--fw-semibold, 600);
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
