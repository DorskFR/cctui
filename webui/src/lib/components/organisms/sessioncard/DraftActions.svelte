<script lang="ts">
	import { m } from '#lib/paraglide/messages.js';
	import { Icon, type IconName, Spinner, Timestamp } from '@dorsk/tsumikit';
	import type { SessionActions, SessionView } from './view';

	let { view, actions }: { view: SessionView; actions: SessionActions } = $props();
</script>

<span
	class="draft-actions"
	role="presentation"
	onpointerdown={(e) => e.stopPropagation()}
	onclick={(e) => e.stopPropagation()}
>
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
	{@render act(
		view.scheduled ? m.sessions_launch_now() : m.sessions_launch(),
		'play',
		'primary',
		() => actions.onLaunch?.(view.s),
		view.draftLaunching
	)}
	{#if view.scheduled}
		{@render act(m.sessions_draft_cancel_schedule(), 'x', '', () => actions.onCancelSchedule?.(view.s))}
	{/if}
	{@render act(m.common_edit(), 'edit', '', () => actions.onEdit?.(view.s))}
	{@render act(m.sessions_discard(), 'trash', 'danger', () => actions.onDiscard?.(view.s))}
</span>

{#snippet act(label: string, icon: IconName, tone: string, run: () => void, busy = false)}
	<button
		type="button"
		class="act {tone}"
		aria-label={label}
		title={label}
		aria-busy={busy || undefined}
		disabled={busy}
		onclick={run}
	>
		<span class="glyph">{#if busy}<Spinner label={undefined} />{:else}<Icon name={icon} size={12} />{/if}</span>
		<span class="word">{label}</span>
	</button>
{/snippet}

<style>
	.draft-actions {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-2);
		flex: none;
	}
	.scheduled {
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
	.act[aria-busy] .glyph {
		display: inline-flex;
	}
	/* Sized to the row line like the subagent toggle; the ::before slab keeps a 24px hit target. */
	.act {
		appearance: none;
		position: relative;
		display: inline-flex;
		align-items: center;
		gap: 4px;
		flex: none;
		padding: 0 8px;
		font: inherit;
		font-size: var(--fs-xs);
		font-weight: var(--fw-medium);
		line-height: max(18px, 1.5em);
		min-height: calc(max(18px, 1.5em) + 2px);
		white-space: nowrap;
		cursor: pointer;
		border-radius: var(--r-pill);
		border: 1px solid var(--border);
		background: none;
		color: var(--text-muted);
	}
	.act::before {
		content: '';
		position: absolute;
		inset: -4px -2px;
	}
	.act:hover:not(:disabled) {
		background: color-mix(in srgb, var(--text) 8%, transparent);
		color: var(--text);
	}
	.act:focus-visible {
		outline: 2px solid var(--accent);
		outline-offset: 1px;
	}
	.act:disabled {
		cursor: default;
		opacity: 0.7;
	}
	.act.primary {
		border-color: var(--btn-primary-edge);
		background: var(--btn-primary-fill);
		color: var(--text-on-accent);
		font-weight: var(--fw-semibold);
	}
	.act.primary:hover:not(:disabled) {
		background: color-mix(in srgb, var(--btn-primary-fill) 88%, var(--text));
		color: var(--text-on-accent);
	}
	.act.danger {
		border-color: color-mix(in srgb, var(--danger) 55%, transparent);
		color: var(--danger);
	}
	.act.danger:hover:not(:disabled) {
		background: color-mix(in srgb, var(--danger) 14%, transparent);
		color: var(--danger);
	}
	/* Narrow rows keep all three actions as icon pills. */
	@container sess-row (max-width: 36.25em) {
		.act,
		.scheduled {
			gap: 0;
		}
		.act {
			padding: 0 6px;
		}
		.glyph {
			display: inline-flex;
		}
		.word {
			display: none;
		}
		.draft-actions {
			gap: var(--sp-1);
		}
	}
</style>
