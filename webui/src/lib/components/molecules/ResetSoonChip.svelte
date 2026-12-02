<script lang="ts">
	import { Badge } from '@dorsk/tsumikit';
	import type { AccountUsageEntry } from '#lib/queries/index.ts';
	import { now as clockNow } from '#lib/clock.svelte.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { resetChipText, resetChipTitle, resetSummary, resetsHref } from './limit-reset.ts';

	let { rows, onnavigate }: { rows: AccountUsageEntry[]; onnavigate?: () => void } = $props();

	const TONE = { none: 'muted', soon: 'warn', imminent: 'danger' } as const;
	const now = $derived(clockNow(60_000));
	const summary = $derived(resetSummary(rows, now, settings.limitResetWarnDays));
</script>

{#if summary}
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
