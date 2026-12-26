<script lang="ts">
	import { Badge, Icon, Link, Text } from '@dorsk/tsumikit';
	import type { AccountUsageEntry } from '#lib/queries/index.ts';
	import { now as clockNow } from '#lib/clock.svelte.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { resetChipText, resetChipTitle, resetSummary, resetTimeLeft, resetsHref } from './limit-reset.ts';

	let {
		rows,
		quiet = false,
		onnavigate
	}: {
		rows: AccountUsageEntry[];
		/** An icon and the count without a pill; the days or hours left join them once they press. */
		quiet?: boolean;
		onnavigate?: () => void;
	} = $props();

	const TONE = { none: 'muted', soon: 'warn', imminent: 'danger' } as const;
	const now = $derived(clockNow(60_000));
	const summary = $derived(resetSummary(rows, now, settings.limitResetWarnDays));
</script>

{#if summary && quiet}
	{@const urgent = summary.urgency !== 'none'}
	<Link
		href={resetsHref(summary)}
		title={resetChipTitle(summary)}
		aria-label={resetChipText(summary)}
		onclick={onnavigate}
		data-reset-soon={summary.urgency}
		style="display:inline-flex;flex:none;align-items:center;gap:var(--sp-0-5);text-decoration:none"
	>
		<Text as="span" size="xs" numeric nowrap tone={urgent ? TONE[summary.urgency] : 'faint'}
			><Icon name="retry" size={11} /> {summary.count}{urgent ? ` · ${resetTimeLeft(summary)?.split(' ')[0]}` : ''}</Text
		>
	</Link>
{:else if summary}
	<Badge
		size="xs"
		shrink={false}
		tone={TONE[summary.urgency]}
		href={resetsHref(summary)}
		title={resetChipTitle(summary)}
		onclick={onnavigate}
		data-reset-soon={summary.urgency}>{resetChipText(summary)}</Badge
	>
{/if}
