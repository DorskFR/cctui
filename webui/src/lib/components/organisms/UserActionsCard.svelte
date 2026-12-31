<script lang="ts">
	import { Badge, Button, Card, Checkbox, Disclosure, Icon, Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { renderMarkdown } from '#lib/markdown.ts';
	import type { UserAction } from '@bindings/UserAction';
	import type { UserActionStatus } from '@bindings/UserActionStatus';
	import type { AnswerUserActionRequest } from '@bindings/AnswerUserActionRequest';
	import type { UserActionAnswered } from '@bindings/UserActionAnswered';
	import { tick } from 'svelte';
	import { errMessage } from '#lib/api.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import UserActionOptions from './UserActionOptions.svelte';
	import { leftOpen, rememberOpen } from './conversation/needsYouFold';
	import { UNDO_MS, UndoClock } from './conversation/undoClock.svelte';
	import { dropAnswerDrafts } from './conversation/answerDraft';
	import { groupUserActions, noteOf, SeenOpen } from './conversation/userActions';

	let {
		actions = [],
		interactive,
		ontick,
		onanswer,
		onundo,
		scope,
		undoMs = UNDO_MS
	}: {
		actions?: UserAction[];
		/** False for an archived or ended session: the list stays readable, ticks stop. */
		interactive: boolean;
		ontick: (id: string, status: UserActionStatus) => void;
		onanswer: (id: string, answer: AnswerUserActionRequest) => Promise<UserActionAnswered>;
		onundo: (id: string) => Promise<UserActionAnswered>;
		/** How long Undo is offered. */
		undoMs?: number;
		/** The session it starts closed for, or as it was left; without one it starts open. */
		scope?: string;
	} = $props();

	/** Open rows shown before "show N more"; blocking rows are never folded. */
	const VISIBLE_OPEN = 8;

	/** Details up to this many characters are open under a question: they are to be
	 *  read before the tap. */
	const LONG_DETAIL = 700;

	// svelte-ignore state_referenced_locally
	const undoing = new UndoClock(() => actions, undoMs);
	const settling = $derived(undoing.ids);
	// Undo brings the words back, so they stay until it is over.
	$effect(() => dropAnswerDrafts(actions.filter((a) => a.status !== 'open' && !settling.has(a.id)).map((a) => a.id)));

	let busy = $state<Record<string, boolean>>({});
	async function run(id: string, act: () => Promise<UserActionAnswered>, refused: string) {
		if (busy[id]) return;
		busy[id] = true;
		try {
			const res = await act();
			if (!res.applied) toasts.info(refused);
			else if (res.items.find((i) => i.id === id)?.status !== 'open' && !res.sent) toasts.info(m.user_actions_kept());
		} catch (e) {
			toasts.error(errMessage(e));
		} finally {
			delete busy[id];
		}
	}
	const give = (id: string, answer: AnswerUserActionRequest) =>
		run(id, () => onanswer(id, answer), m.user_actions_already_answered());
	const undo = (id: string) => run(id, () => onundo(id), m.user_actions_already_sent());

	let open = $derived(!scope || leftOpen(scope));
	/** Anew each time the list is opened. */
	const seen = $derived(open ? new SeenOpen() : undefined);
	$effect(() => seen?.note(actions));

	const groups = $derived(groupUserActions(actions, settling, seen?.ids));
	let showAll = $state(false);

	let fold = $state<HTMLElement>();

	async function setOpen(next: boolean) {
		open = next;
		if (scope) rememberOpen(scope, next);
		if (!next) return;
		await tick();
		// The card is last in the transcript: its list opens below the visible end.
		fold?.scrollIntoView({ block: 'nearest' });
	}

	const leading = $derived(groups ? groups.open.filter((a) => a.blocking).length : 0);
	const visible = $derived.by(() => {
		if (!groups) return [];
		if (showAll) return groups.open;
		return groups.open.slice(0, Math.max(VISIBLE_OPEN, leading));
	});
	const hidden = $derived(groups ? groups.open.length - visible.length : 0);
	const done = $derived(groups ? groups.resolved.filter((a) => a.status === 'done').length : 0);
	const dropped = $derived(groups ? groups.resolved.length - done : 0);
	const resolvedSummary = $derived(
		[
			done > 0 ? m.user_actions_done_count({ count: done }) : '',
			dropped > 0 ? m.user_actions_dropped_count({ count: dropped }) : ''
		]
			.filter(Boolean)
			.join(' · ')
	);
</script>

{#snippet title(a: UserAction)}
	<span class="ua-title" data-ua-title>
		{#if a.blocking}<Icon name="alert-circle" tone="warn" label={m.user_actions_blocking_badge()} />{/if}
		<Text size="sm" weight={a.blocking ? 'semibold' : undefined}>{a.title}</Text>
	</span>
{/snippet}

<!-- The kit turns every chevron inside an open disclosure, nested ones too. -->
{#snippet chevron(open: boolean)}
	<span class="ua-chevron"><Icon name={open ? 'chevron-up' : 'chevron-down'} /></span>
{/snippet}

{#snippet item(a: UserAction)}
	<li class="ua-item" class:ua-blocking={a.blocking} data-ua-row data-blocking={a.blocking || undefined}>
		{#if interactive && !a.options?.length && !settling.has(a.id)}
			<span class="ua-check">
				<Checkbox
					label={a.title}
					labelHidden
					checked={a.status === 'done'}
					disabled={a.status !== 'open'}
					onchange={() => ontick(a.id, 'done')}
				/>
			</span>
		{/if}
		<div class="ua-body">
			{#if a.detail}
				<Disclosure chevron={false} flush open={!!a.options?.length && a.detail.length <= LONG_DETAIL}>
					{#snippet header({ open })}
						<span class="ua-line">{@render title(a)}{@render chevron(open)}</span>
					{/snippet}
					<div class="ua-detail md-read">{@html renderMarkdown(a.detail ?? '')}</div>
				</Disclosure>
			{:else}
				{@render title(a)}
			{/if}
			{#if settling.has(a.id) || (a.status === 'done' && a.options?.length)}
				<div class="ua-given" role="status">
					<Icon name="check-circle" tone="ok" />
					<Text size="sm">{m.user_actions_answered({ answer: noteOf(a) })}</Text>
					{#if settling.has(a.id)}
						<Button variant="link" size="sm" disabled={busy[a.id]} onclick={() => undo(a.id)}>{m.user_actions_undo()}</Button>
					{/if}
				</div>
			{:else if a.status === 'dropped' && a.options?.length}
				<div class="ua-given" role="status">
					<Icon name="x-circle" />
					<Text size="sm" tone="faint">{m.user_actions_status_dropped()}</Text>
				</div>
			{:else if interactive && a.options?.length}
				<UserActionOptions
					item={a.id}
					title={a.title}
					options={a.options}
					multi={a.multi}
					disabled={busy[a.id]}
					onanswer={(answer) => give(a.id, answer)}
				/>
			{/if}
		</div>
	</li>
{/snippet}

{#if groups}
	<Card padding="sm" style="margin:var(--sp-2) 0">
		<div class="ua-fold" bind:this={fold}>
			<Disclosure size="compact" chevron="start" flush {open} onchange={setOpen}>
				{#snippet header()}
					<div class="ua-head">
						<Text size="sm" weight="semibold">{m.user_actions_heading()}</Text>
						<Badge tone="neutral" size="xs">{groups.waiting}</Badge>
						{#if groups.blocking > 0}
							<Badge tone="warn" size="xs">{m.user_actions_blocking_badge()}</Badge>
						{/if}
					</div>
				{/snippet}
				<div class="ua-panel">
					{#if leading > 0}
						<ul class="ua-list ua-blocking-group" aria-label={m.user_actions_blocking_badge()}>
							{#each visible.filter((a) => a.blocking) as a (a.id)}
								{@render item(a)}
							{/each}
						</ul>
					{/if}
					{#if visible.some((a) => !a.blocking)}
						<ul class="ua-list">
							{#each visible.filter((a) => !a.blocking) as a (a.id)}
								{@render item(a)}
							{/each}
						</ul>
					{/if}
					{#if groups.open.length > Math.max(VISIBLE_OPEN, leading)}
						<div class="ua-more">
							<Button variant="link" size="sm" onclick={() => (showAll = !showAll)}>
								{showAll ? m.user_actions_show_less() : m.user_actions_show_more({ count: hidden })}
							</Button>
						</div>
					{/if}
					{#if groups.resolved.length > 0}
						<div class="ua-done">
							<Disclosure size="compact" chevron={false} flush>
								{#snippet header({ open })}
									{@render chevron(open)}
									<span class="ua-resolved-head"><Text tone="faint" size="xs">{resolvedSummary}</Text></span>
								{/snippet}
								<ul class="ua-list ua-resolved">
									{#each groups.resolved as a (a.id)}
										<li class="ua-item ua-resolved-row" class:ua-dropped={a.status === 'dropped'}>
											<span class="ua-mark">
												{#if a.status === 'done'}
													<Icon name="check-circle" tone="ok" label={m.user_actions_status_done()} />
												{:else}
													<Icon name="x-circle" label={m.user_actions_status_dropped()} />
												{/if}
											</span>
											<span class="ua-resolved-text">
												<span class="ua-resolved-title"><Text size="xs" tone="faint">{a.title}</Text></span>
												{#if a.note}<Text size="xs" tone="faint" italic>{noteOf(a)}</Text>{/if}
											</span>
										</li>
									{/each}
								</ul>
							</Disclosure>
						</div>
					{/if}
				</div>
			</Disclosure>
		</div>
	</Card>
{/if}

<style>
	.ua-fold {
		scroll-margin-block: var(--sp-6);
	}
	.ua-head {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
	}
	.ua-panel {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		padding-top: var(--sp-2);
		color: var(--text);
	}
	.ua-line {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		width: 100%;
	}
	.ua-line > .ua-title {
		flex: 1 1 auto;
	}
	.ua-chevron {
		display: inline-flex;
		flex: none;
		color: var(--text-muted);
	}
	.ua-list {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		margin: 0;
		padding: 0;
		list-style: none;
		min-width: 0;
		text-align: start;
	}
	.ua-item {
		display: flex;
		align-items: flex-start;
		gap: var(--sp-2);
		min-width: 0;
		padding: var(--sp-1) var(--sp-2);
		border-inline-start: 3px solid transparent;
		border-radius: var(--r-sm);
	}
	.ua-item.ua-blocking {
		border-inline-start-color: var(--warn);
		background: color-mix(in srgb, var(--warn) 12%, transparent);
	}
	.ua-check {
		flex: none;
		display: inline-flex;
		align-items: center;
		min-height: calc(var(--fs-sm) * 1.5);
	}
	.ua-body {
		flex: 1 1 auto;
		min-width: 0;
	}
	.ua-title {
		display: inline-flex;
		align-items: baseline;
		gap: var(--sp-1);
		min-width: 0;
		text-align: start;
		overflow-wrap: anywhere;
	}
	/* The kit makes a disclosure header a full touch target with its text in the
	   middle: the first line and the checkbox share that middle. */
	@media (pointer: coarse) {
		/* A touch target brings its own room: none on top of it. */
		.ua-fold {
			margin-block: calc(-1 * var(--sp-2));
		}
		.ua-panel {
			padding-top: 0;
		}
		.ua-done {
			margin-top: calc(-1 * var(--sp-2));
		}
		.ua-list:not(.ua-resolved) {
			gap: 0;
		}
		.ua-item:not(.ua-resolved-row) {
			padding-block: 0;
		}
		.ua-check {
			min-height: var(--touch-target);
		}
		.ua-title {
			padding-block: max(0px, calc((var(--touch-target) - 1lh) / 2));
		}
	}
	.ua-detail {
		padding-top: var(--sp-1);
		font-size: var(--fs-xs);
		color: var(--text-muted);
		text-align: start;
		overflow-wrap: anywhere;
		min-width: 0;
	}
	.ua-given {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-height: var(--touch-target);
	}
	.ua-more {
		display: flex;
		justify-content: flex-start;
		padding-inline-start: var(--sp-2);
	}
	.ua-resolved {
		padding-top: var(--sp-1);
	}
	.ua-resolved-head {
		padding-block: var(--sp-1);
	}
	.ua-resolved-row {
		align-items: baseline;
		padding-block: 0;
	}
	.ua-mark {
		flex: none;
		display: inline-flex;
		font-size: var(--fs-xs);
		color: var(--text-faint);
	}
	.ua-resolved-text {
		display: flex;
		flex-wrap: wrap;
		column-gap: var(--sp-2);
		min-width: 0;
	}
	.ua-resolved-title {
		text-decoration: line-through;
	}
	.ua-resolved-row.ua-dropped .ua-resolved-title {
		text-decoration: none;
		opacity: 0.7;
	}
</style>
