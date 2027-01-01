<script lang="ts">
	import { Checkbox, Timestamp } from '@dorsk/tsumikit';
	import type { LostWorkerJob } from '@bindings/LostWorkerJob';
	import { sessionHref } from '#lib/sessionFailureToast.ts';
	import { blockedText, didText, endShort, jobTitle } from '#lib/workerJobText.ts';

	let {
		job,
		marked,
		disabled = false,
		onmark,
		onleave
	}: {
		job: LostWorkerJob;
		marked: boolean;
		disabled?: boolean;
		onmark: (marked: boolean) => void;
		/** Its session is opened. */
		onleave?: () => void;
	} = $props();

	const title = $derived(jobTitle(job));
	const did = $derived(didText(job));
</script>

{#snippet words()}
	<span class="title">{title}</span>
	<!-- The exception first: the end of the line may be cut. -->
	<span class="why" title={job.detail}
		>{#if did}<span class="did">{did}</span>{' · '}{/if}{endShort(job)} · <Timestamp
			value={job.dispatched_at}
			mode="relative"
			size="xs"
			tone="inherit"
		/>{#if job.rerun_blocked}{' · '}{blockedText(job.rerun_blocked)}{/if}</span
	>
{/snippet}

<li class="row" class:marked data-journey="lost-job" data-end={job.end}>
	<span class="box">
		<Checkbox label={title} labelHidden checked={marked} {disabled} onchange={() => onmark(!marked)} />
	</span>
	{#if job.has_session}
		<a class="main" href={sessionHref(job.session_id)} onclick={() => onleave?.()}>{@render words()}</a>
	{:else}
		<span class="main">{@render words()}</span>
	{/if}
</li>

<style>
	.row {
		display: flex;
		align-items: stretch;
		border-bottom: 1px solid var(--border);
	}
	.row:last-child {
		border-bottom: 0;
	}
	.marked {
		background: color-mix(in srgb, var(--accent) 12%, transparent);
	}
	.box {
		display: grid;
		place-items: center;
		flex: none;
		width: 2.75rem;
	}
	.main {
		display: flex;
		flex-direction: column;
		justify-content: center;
		gap: var(--sp-0-5);
		flex: 1;
		min-width: 0;
		min-height: 2.75rem;
		padding: var(--sp-1) var(--sp-3) var(--sp-1) 0;
		color: inherit;
		text-decoration: none;
	}
	.title {
		overflow: hidden;
		font-weight: var(--fw-semibold);
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.why {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: var(--fs-xs);
		color: var(--text-muted);
	}
	.did {
		color: var(--warn);
	}
	@media (hover: hover) {
		a.main:hover .title {
			text-decoration: underline;
		}
	}
</style>
