<script lang="ts">
	import { Badge, Disclosure, IconButton } from '@dorsk/tsumikit';
	import type { OutcomeStatus } from '@bindings/OutcomeStatus';
	import type { SessionOutcome } from '@bindings/SessionOutcome';
	import { renderMarkdown } from '#lib/markdown.ts';
	import { outcomeTone, outcomeView, setOutcomeView, type OutcomeView } from '#lib/outcome.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		outcome,
		repeated = false
	}: {
		outcome: SessionOutcome | null | undefined;
		/** The newest reply already says the body: show the headline and evidence only. */
		repeated?: boolean;
	} = $props();

	const LABEL: Record<OutcomeStatus, () => string> = {
		result: m.outcome_status_result,
		needs_input: m.outcome_status_needs_input,
		failed: m.outcome_status_failed,
		ended_without_outcome: m.outcome_status_ended_without_outcome
	};

	let chosen = $state<{ id: string; view: OutcomeView } | null>(null);
	const view = $derived.by((): OutcomeView => {
		if (!outcome) return 'collapsed';
		return chosen?.id === outcome.id ? chosen.view : outcomeView(outcome.session_id, outcome.id);
	});
	function choose(next: OutcomeView) {
		if (!outcome) return;
		chosen = { id: outcome.id, view: next };
		setOutcomeView(outcome.session_id, outcome.id, next);
	}

	const bodyHtml = $derived(outcome?.body && !repeated ? renderMarkdown(outcome.body) : null);
	const isLink = (e: string) => /^https?:\/\//.test(e);
</script>

{#if outcome && outcome.source !== 'inferred' && view !== 'dismissed'}
	<section class="outcome" aria-label={m.outcome_label()} data-testid="outcome-strip">
		<div class="disclosure">
			<Disclosure
				chevron="start"
				size="compact"
				lazy
				open={view === 'expanded'}
				onchange={(open) => choose(open ? 'expanded' : 'collapsed')}
			>
				{#snippet header()}
					<span class="strip">
						<Badge tone={outcomeTone(outcome.status)} size="xs">{LABEL[outcome.status]()}</Badge>
						<span class="headline" title={outcome.headline}>{outcome.headline}</span>
					</span>
				{/snippet}
				<div class="detail" data-testid="outcome-detail">
					{#if bodyHtml}
						<div class="body">{@html bodyHtml}</div>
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
				</div>
			</Disclosure>
		</div>
		<IconButton
			icon="x"
			variant="ghost"
			box="xs"
			label={m.outcome_dismiss()}
			onclick={() => choose('dismissed')}
		/>
	</section>
{/if}

<style>
	.outcome {
		flex: none;
		display: flex;
		align-items: flex-start;
		gap: var(--sp-1);
		min-width: 0;
		max-width: 100%;
		padding-right: var(--sp-1);
		border-bottom: 1px solid var(--border-subtle, var(--border));
		font-size: var(--fs-xs);
		overflow: hidden;
	}
	.disclosure {
		flex: 1;
		min-width: 0;
	}
	.strip {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
		font-size: var(--fs-xs);
		font-weight: var(--fw-normal);
	}
	.headline {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--text);
	}
	.detail {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		max-height: 32vh;
		overflow-y: auto;
		overflow-x: hidden;
		padding: 0 var(--sp-2) var(--sp-2);
	}
	.body {
		color: var(--text-muted);
		overflow-wrap: anywhere;
	}
	.evidence {
		margin: 0;
		padding-left: var(--sp-4);
		overflow-wrap: anywhere;
	}
</style>
