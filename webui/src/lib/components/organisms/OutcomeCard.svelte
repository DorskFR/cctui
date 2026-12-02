<script lang="ts">
	import { Badge, Card, IconButton } from '@dorsk/tsumikit';
	import type { OutcomeStatus } from '@bindings/OutcomeStatus';
	import type { SessionOutcome } from '@bindings/SessionOutcome';
	import { renderMarkdown } from '#lib/markdown.ts';
	import {
		bodyInLastReply,
		outcomeAtTail,
		outcomeTone,
		outcomeView,
		setOutcomeView,
		type OutcomeView
	} from '#lib/outcome.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		outcome,
		variant = 'strip',
		lines = []
	}: {
		outcome: SessionOutcome | null | undefined;
		/** `strip`: the pinned one-line summary. `inline`: the full card closing the transcript. */
		variant?: 'strip' | 'inline';
		lines?: readonly { role: string; text?: string; ts: number }[];
	} = $props();

	const LABEL: Record<OutcomeStatus, () => string> = {
		result: m.outcome_status_result,
		needs_input: m.outcome_status_needs_input,
		failed: m.outcome_status_failed,
		ended_without_outcome: m.outcome_status_ended_without_outcome
	};

	let chosen = $state<{ id: string; view: OutcomeView } | null>(null);
	const view = $derived.by((): OutcomeView => {
		if (!outcome) return 'shown';
		return chosen?.id === outcome.id ? chosen.view : outcomeView(outcome.session_id, outcome.id);
	});
	function dismiss() {
		if (!outcome) return;
		chosen = { id: outcome.id, view: 'dismissed' };
		setOutcomeView(outcome.session_id, outcome.id, 'dismissed');
	}

	const real = $derived(!!outcome && outcome.source !== 'inferred');
	const inline = $derived(variant === 'inline' && real && outcomeAtTail(outcome, lines));
	const bodyHtml = $derived(
		inline && outcome?.body && !bodyInLastReply(outcome.body, lines) ? renderMarkdown(outcome.body) : null
	);
	const isLink = (e: string) => /^https?:\/\//.test(e);
</script>

{#if outcome && variant === 'strip' && real && view !== 'dismissed'}
	<section class="outcome" aria-label={m.outcome_label()} data-testid="outcome-strip">
		<span class="strip">
			<Badge tone={outcomeTone(outcome.status)} size="xs">{LABEL[outcome.status]()}</Badge>
			<span class="headline" title={outcome.headline}>{outcome.headline}</span>
		</span>
		<IconButton icon="x" variant="ghost" box="xs" label={m.outcome_dismiss()} onclick={dismiss} />
	</section>
{:else if outcome && inline}
	<Card
		as="section"
		tone={outcomeTone(outcome.status)}
		surface="raised"
		padding="sm"
		gap="var(--sp-2)"
		aria-label={m.outcome_label()}
		data-testid="outcome-inline"
	>
		<span class="inline-head">
			<Badge tone={outcomeTone(outcome.status)} size="xs">{LABEL[outcome.status]()}</Badge>
			<strong class="inline-headline">{outcome.headline}</strong>
		</span>
		{#if bodyHtml}
			<div class="body" data-testid="outcome-body">{@html bodyHtml}</div>
		{/if}
		{#if outcome.evidence?.length}
			<ul class="evidence" aria-label={m.outcome_evidence()}>
				{#each outcome.evidence as e (e)}
					<li>
						{#if isLink(e)}<a href={e} target="_blank" rel="noreferrer noopener">{e}</a>{:else}<code
								>{e}</code
							>{/if}
					</li>
				{/each}
			</ul>
		{/if}
	</Card>
{/if}

<style>
	.outcome {
		flex: none;
		display: flex;
		align-items: center;
		gap: var(--sp-1);
		min-width: 0;
		max-width: 100%;
		padding: var(--sp-1) var(--sp-1) var(--sp-1) var(--sp-3);
		border-bottom: 1px solid var(--border-subtle, var(--border));
		font-size: var(--fs-xs);
		overflow: hidden;
	}
	.strip {
		flex: 1;
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
	}
	.headline {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--text);
	}
	.inline-head {
		display: flex;
		align-items: baseline;
		flex-wrap: wrap;
		gap: var(--sp-2);
		min-width: 0;
	}
	.inline-headline {
		min-width: 0;
		overflow-wrap: anywhere;
		color: var(--text);
	}
	.body {
		min-width: 0;
		color: var(--text);
		overflow-wrap: anywhere;
	}
	.evidence {
		margin: 0;
		padding-left: var(--sp-4);
		font-size: var(--fs-xs);
		overflow-wrap: anywhere;
	}
</style>
