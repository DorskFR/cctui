<script lang="ts">
	import { m } from '#lib/paraglide/messages.js';
	import { Button, ButtonGroup, Icon, Timestamp } from '@dorsk/tsumikit';
	import type { SessionActions, SessionView } from './view';

	let { view, actions }: { view: SessionView; actions: SessionActions } = $props();

	const launchLabel = $derived(view.scheduled ? m.sessions_launch_now() : m.sessions_launch());
	const stop = (e: Event) => e.stopPropagation();
</script>

<span class="draft-actions">
	{#if view.scheduled}
		<span
			class="scheduled"
			class:failed={!!view.scheduled.error}
			title={view.scheduled.error ?? `${m.sessions_draft_launches_at()} ${view.scheduled.at.toLocaleString()}`}
			data-journey="draft-scheduled"
		>
			<span class="glyph"><Icon name="clock" size={12} /></span>
			<span class="word">
				{#if view.scheduled.error}
					{m.sessions_draft_launch_failed({ error: view.scheduled.error })}
				{:else}
					{m.sessions_draft_launches_at()}
					<Timestamp value={view.scheduled.at} mode="datetime" tone="inherit" />
				{/if}
			</span>
		</span>
	{/if}
	<ButtonGroup
		label={m.sessions_draft_actions()}
		size="sm"
		collapseLabels="container"
		data-journey="draft-actions"
		onpointerdown={stop}
		onclick={stop}
	>
		<Button
			variant="primary"
			loading={view.draftLaunching}
			title={launchLabel}
			onclick={() => actions.onLaunch?.(view.s)}><Icon name="play" /><span data-label>{launchLabel}</span></Button
		>
		{#if view.scheduled}
			<Button title={m.sessions_draft_cancel_schedule()} onclick={() => actions.onCancelSchedule?.(view.s)}
				><Icon name="x" /><span data-label>{m.sessions_draft_cancel_schedule()}</span></Button
			>
		{/if}
		<Button title={m.common_edit()} onclick={() => actions.onEdit?.(view.s)}
			><Icon name="edit" /><span data-label>{m.common_edit()}</span></Button
		>
		<Button variant="danger" title={m.sessions_discard()} onclick={() => actions.onDiscard?.(view.s)}
			><Icon name="trash" /><span data-label>{m.sessions_discard()}</span></Button
		>
	</ButtonGroup>
</span>

<style>
	* {
		touch-action: pan-y;
	}
	.draft-actions {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-2);
		flex: none;
		min-width: 0;
	}
	.scheduled {
		display: inline-flex;
		align-items: center;
		font-size: var(--fs-xs);
		color: var(--text-muted);
		white-space: nowrap;
	}
	.scheduled.failed {
		color: var(--danger);
	}
	.glyph {
		display: none;
		align-items: center;
	}
	@container sess-row (max-width: 36.25em) {
		.glyph {
			display: inline-flex;
		}
		.word {
			display: none;
		}
	}
</style>
