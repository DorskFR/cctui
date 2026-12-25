<script lang="ts">
	import { Card, Link, Prose, Text } from '@dorsk/tsumikit';
	import type { SessionOutcome } from '@bindings/SessionOutcome';
	import { renderMarkdown } from '#lib/markdown.ts';
	import { bodyInLastReply } from '#lib/outcome.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		outcome,
		lines,
		id
	}: {
		outcome: SessionOutcome;
		lines: readonly { role: string; text?: string }[];
		id: string;
	} = $props();

	const bodyHtml = $derived(
		outcome.body && !bodyInLastReply(outcome.body, lines) ? renderMarkdown(outcome.body) : null
	);
	const isLink = (e: string) => /^https?:\/\//.test(e);
</script>

<div class="outcome-details" {id} data-testid="outcome-details">
	<Card as="section" surface="raised" padding="sm" gap="var(--sp-2)" aria-label={m.outcome_label()}>
		<Text as="p" weight="semibold" tone="default" wrap="anywhere">{outcome.headline}</Text>
		{#if bodyHtml}
			<div class="body" data-testid="outcome-body"><Prose html={bodyHtml} compact wrap /></div>
		{/if}
		{#if outcome.evidence?.length}
			<ul class="evidence" aria-label={m.outcome_evidence()}>
				{#each new Set(outcome.evidence) as e (e)}
					<li>
						{#if isLink(e)}
							<Link href={e} target="_blank" rel="noreferrer noopener"
								><Text mono wrap="anywhere">{e}</Text></Link
							>
						{:else}
							<Text variant="code" wrap="anywhere">{e}</Text>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}
	</Card>
</div>

<style>
	.outcome-details {
		flex: none;
		max-height: 45%;
		min-width: 0;
		overflow-x: hidden;
		overflow-y: auto;
		padding: var(--sp-2);
		border-top: 1px solid var(--border-subtle, var(--border));
	}
	.body {
		min-width: 0;
		overflow-wrap: anywhere;
	}
	.evidence {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		margin: 0;
		padding-left: var(--sp-4);
		min-width: 0;
		font-size: var(--fs-xs);
		overflow-wrap: anywhere;
	}
</style>
