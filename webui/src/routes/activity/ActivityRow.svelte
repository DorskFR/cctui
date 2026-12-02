<script lang="ts">
	import { Badge, Button, Link, Text } from '@dorsk/tsumikit';
	import FailedDispatchCard from '#lib/components/molecules/FailedDispatchCard.svelte';
	import { m } from '#lib/paraglide/messages.js';
	import type { ActivityEntry, ActivityKind, ActivityState, RowAction } from './activity.logic';

	let {
		entry,
		focused = false,
		onaction
	}: {
		entry: ActivityEntry;
		focused?: boolean;
		onaction: (entry: ActivityEntry, action: RowAction) => Promise<void>;
	} = $props();

	let open = $state(false);
	let busy = $state(false);
	const expanded = $derived(open || focused);

	const kindLabel: Record<ActivityKind, () => string> = {
		inbox: m.activity_kind_inbox,
		dispatch: m.activity_kind_dispatch,
		event: m.activity_kind_event,
		notification: m.activity_kind_notification
	};
	const stateTone: Record<ActivityState, 'danger' | 'warn' | 'ok' | 'muted'> = {
		failed: 'danger',
		pending: 'warn',
		ok: 'ok',
		cancelled: 'muted'
	};
	const time = $derived(
		new Date(entry.at).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' })
	);
	const failed = $derived(entry.state === 'failed');
	const hasDetail = $derived(!!entry.detail || !!entry.dispatch);

	async function run(action: RowAction) {
		busy = true;
		try {
			await onaction(entry, action);
		} finally {
			busy = false;
		}
	}
</script>

<li
	class="row"
	class:focused
	data-journey="activity-row"
	data-kind={entry.kind}
	data-state={entry.state}
	data-key={entry.key}
>
	<time class="time" datetime={new Date(entry.at).toISOString()} title={new Date(entry.at).toLocaleString()}>
		{time}
	</time>
	<span class="kind"><Badge size="xs">{kindLabel[entry.kind]()}</Badge></span>
	<span class="source" title={entry.sourceId ?? undefined}>
		<Text size="sm" weight="medium" truncate>{entry.source}</Text>
	</span>
	<span class="summary"><Text size="sm" tone="muted" truncate>{entry.summary}</Text></span>
	<span class="outcome">
		<Badge size="xs" tone={stateTone[entry.state]} truncate maxWidth="12rem">{entry.outcome}</Badge>
	</span>
	<span class="actions">
		{#if entry.href}
			<Link href={entry.href}>{m.activity_open()}</Link>
		{/if}
		{#if failed && entry.retry}
			<Button size="sm" variant="link" disabled={busy} onclick={() => run('retry')}>
				{m.activity_retry()}
			</Button>
		{/if}
		{#if failed && hasDetail}
			<Button size="sm" variant="link" aria-expanded={expanded} onclick={() => (open = !expanded)}>
				{expanded ? m.activity_hide_details() : m.activity_details()}
			</Button>
		{/if}
		{#if failed && entry.dismiss}
			<Button size="sm" variant="link" disabled={busy} onclick={() => run('dismiss')}>
				{m.activity_dismiss()}
			</Button>
		{/if}
		{#if entry.cancel}
			<Button size="sm" variant="link" disabled={busy} onclick={() => run('cancel')}>
				{m.activity_cancel()}
			</Button>
		{/if}
	</span>
	{#if failed && expanded && entry.dispatch}
		<div class="detail-card" data-journey="activity-detail">
			<FailedDispatchCard
				dispatch={entry.dispatch}
				expanded
				onrerun={() => onaction(entry, 'retry')}
				ondismiss={entry.dismiss ? () => onaction(entry, 'dismiss') : undefined}
			/>
		</div>
	{:else if failed && expanded && entry.detail}
		<pre class="detail" data-journey="activity-detail">{entry.detail}</pre>
	{/if}
</li>

<style>
	.row {
		display: grid;
		grid-template-columns: 3.25rem 6.5rem minmax(6rem, 14rem) minmax(0, 1fr) auto auto;
		align-items: center;
		gap: var(--sp-2);
		min-height: 32px;
		padding: var(--sp-1) var(--sp-2);
		border-radius: var(--r-sm);
	}
	.row:hover {
		background: var(--bg-elevated);
	}
	.row.focused {
		box-shadow: 0 0 0 2px var(--accent);
	}
	.time {
		color: var(--text-faint);
		font-size: var(--fs-xs);
		font-variant-numeric: tabular-nums;
	}
	.source,
	.summary {
		min-width: 0;
	}
	.actions {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-2);
		justify-self: end;
	}
	.detail-card {
		grid-column: 1 / -1;
		min-width: 0;
	}
	.detail {
		grid-column: 1 / -1;
		margin: 0;
		padding: var(--sp-2);
		border-radius: var(--r-sm);
		background: var(--bg-elevated-2);
		font-family: var(--font-mono);
		font-size: var(--fs-xs);
		white-space: pre-wrap;
		overflow-wrap: anywhere;
		max-height: 16rem;
		overflow: auto;
	}
	@media (max-width: 47.999rem) {
		.row {
			grid-template-columns: auto auto minmax(0, 1fr) auto;
			grid-template-areas:
				'time kind source outcome'
				'summary summary summary summary'
				'actions actions actions actions';
		}
		.time {
			grid-area: time;
		}
		.kind {
			grid-area: kind;
		}
		.source {
			grid-area: source;
		}
		.outcome {
			grid-area: outcome;
		}
		.summary {
			grid-area: summary;
		}
		.actions {
			grid-area: actions;
			justify-self: start;
		}
		.actions:empty {
			display: none;
		}
	}
</style>
