<script lang="ts">
	import { Button, Checkbox, ConfirmModal, Text } from '@dorsk/tsumikit';
	import type { LostWorkerJob } from '@bindings/LostWorkerJob';
	import type { WaitingWorkerJob } from '@bindings/WaitingWorkerJob';
	import LostJobRow from '#lib/components/molecules/LostJobRow.svelte';
	import { jobTitle, rerunQuestion, roomsText } from '#lib/workerJobText.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { getLocale } from '#lib/paraglide/runtime.js';

	let {
		lost,
		waiting,
		onrerun,
		ondismiss,
		onleave
	}: {
		lost: LostWorkerJob[];
		waiting: WaitingWorkerJob[];
		onrerun: (ids: string[]) => Promise<unknown>;
		ondismiss: (ids: string[]) => void;
		onleave?: () => void;
	} = $props();

	let marks = $state.raw<ReadonlySet<string>>(new Set());
	let asks = $state(false);
	let busy = $state(false);

	/** A job that left the list takes its mark with it. */
	const marked = $derived(lost.filter((j) => marks.has(j.session_id)));
	const again = $derived(marked.filter((j) => !j.rerun_blocked));
	const all = $derived(lost.length > 0 && marked.length === lost.length);

	function mark(id: string, on: boolean) {
		const next = new Set(marks);
		if (on) next.add(id);
		else next.delete(id);
		marks = next;
	}

	/** One job that did nothing outside starts at once; anything more is asked. */
	function rerun() {
		if (again.length > 1 || again.some((j) => j.progress.pushed || j.progress.posted || !j.progress.known)) asks = true;
		else void start();
	}

	async function start() {
		if (busy) return;
		busy = true;
		const ids = again.map((j) => j.session_id);
		try {
			await onrerun(ids);
			marks = new Set();
		} finally {
			busy = false;
			asks = false;
		}
	}

	function dismiss() {
		const ids = marked.map((j) => j.session_id);
		marks = new Set();
		ondismiss(ids);
	}

	const since = (at: string) =>
		new Date(at).toLocaleString(getLocale(), { dateStyle: 'short', timeStyle: 'short' });
</script>

{#if lost.length > 0}
	{#if lost.length > 1}
		<div class="all">
			<Checkbox
				size="sm"
				label={m.worker_jobs_mark_all()}
				checked={all}
				indeterminate={marked.length > 0 && !all}
				disabled={busy}
				onchange={() => (marks = all ? new Set() : new Set(lost.map((j) => j.session_id)))}
			/>
		</div>
	{/if}
	<ul class="list">
		{#each lost as job (job.session_id)}
			<LostJobRow
				{job}
				marked={marks.has(job.session_id)}
				disabled={busy}
				onmark={(on) => mark(job.session_id, on)}
				{onleave}
			/>
		{/each}
	</ul>
	<div class="bar">
		<Button disabled={again.length === 0} loading={busy} onclick={rerun}>
			{again.length > 1 ? m.worker_jobs_run_again({ count: again.length }) : m.worker_job_run_again()}
		</Button>
		<Button variant="ghost" disabled={marked.length === 0 || busy} onclick={dismiss}>
			{marked.length > 1 ? m.worker_jobs_dismiss({ count: marked.length }) : m.dispatch_failed_dismiss()}
		</Button>
	</div>
{/if}
{#if waiting.length > 0}
	<div class="waits">
		<Text size="xs" tone="muted" weight="semibold">{m.worker_job_waiting_heading()}</Text>
		{#each waiting as job (job.session_id)}
			<div class="wait" data-journey="waiting-job">
				<span class="name">{jobTitle(job)}</span>
				<Text size="xs" tone="muted">{m.worker_job_waiting({ rooms: roomsText(job.rooms), since: since(job.since) })}</Text>
			</div>
		{/each}
	</div>
{/if}

<ConfirmModal
	bind:open={asks}
	title={m.worker_jobs_again_title({ count: again.length })}
	message={rerunQuestion(again)}
	confirmLabel={again.length > 1 ? m.worker_jobs_run_again({ count: again.length }) : m.worker_job_run_again()}
	{busy}
	onconfirm={start}
/>

<style>
	.all {
		display: flex;
		align-items: center;
		min-height: 2.75rem;
		padding-left: var(--sp-3);
		border-bottom: 1px solid var(--border);
		color: var(--text-muted);
	}
	.list {
		margin: 0;
		padding: 0;
		list-style: none;
	}
	.bar {
		position: sticky;
		bottom: 0;
		display: flex;
		gap: var(--sp-2);
		padding: var(--sp-2) var(--sp-3);
		border-top: 1px solid var(--border);
		background: var(--bg-elevated);
	}
	.waits {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		padding: var(--sp-3);
		border-top: 1px solid var(--border);
	}
	.wait {
		display: flex;
		flex-direction: column;
		min-width: 0;
	}
	.name {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	@media (pointer: coarse) {
		.bar {
			--control-height: 2.75rem;
		}
	}
</style>
