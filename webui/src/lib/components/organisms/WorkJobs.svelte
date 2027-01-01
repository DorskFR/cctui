<script lang="ts" module>
	/** The bell's one entry for all of them. */
	export type JobsEntry = {
		title: string;
		time: string;
		/** Lost ones wait for a decision; waiting for room needs none. */
		counts: boolean;
		/** Their own notices, which the entry stands for. */
		records: readonly string[];
		open: () => void;
	};
</script>

<script lang="ts">
	import { onDestroy, type Snippet } from 'svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import { Button, Drawer } from '@dorsk/tsumikit';
	import { errMessage } from '#lib/api.ts';
	import { DismissLater } from '#lib/dismissLater.svelte.ts';
	import { useWorkerJobAnswers, useWorkerJobs } from '#lib/queries/workerJobs.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { jobsLine } from '#lib/workerJobText.ts';
	import { m } from '#lib/paraglide/messages.js';
	import WorkJobList from './WorkJobList.svelte';

	let { children }: { children: Snippet<[JobsEntry | null]> } = $props();

	const phone = new MediaQuery('(max-width: 47.99rem)');
	const jobs = useWorkerJobs();
	const answers = useWorkerJobAnswers();

	const each = async (ids: string[], answer: (id: string) => Promise<unknown>) => {
		for (const id of ids) await answer(id).catch((e) => toasts.error(errMessage(e)));
	};
	const gone = new DismissLater((ids) => each(ids, answers.dismiss));
	onDestroy(() => gone.flush());

	const all = $derived(jobs.data?.needs_you ?? []);
	const lost = $derived(all.filter((j) => !gone.ids.includes(j.session_id)));
	const waiting = $derived(jobs.data?.waiting ?? []);
	const some = $derived(lost.length + waiting.length > 0);
	let open = $state(false);

	const entry = $derived<JobsEntry | null>(
		some
			? {
					title: jobsLine(lost, waiting),
					time: [...lost.map((j) => j.dispatched_at), ...waiting.map((j) => j.since)].sort().at(-1) ?? '',
					counts: lost.length > 0,
					records: all.map((j) => j.session_id),
					open: () => (open = true)
				}
			: null
	);
	$effect(() => {
		if (!some && gone.ids.length === 0) open = false;
	});
</script>

<svelte:window onpagehide={() => gone.flush()} />

{@render children(entry)}

{#if open}
	<Drawer
		side={phone.current ? 'bottom' : 'right'}
		width="34rem"
		flush
		title={m.worker_jobs_heading()}
		onclose={() => (open = false)}
	>
		<WorkJobList {lost} {waiting} onrerun={(ids) => each(ids, answers.runAgain)} ondismiss={(ids) => gone.add(ids)} onleave={() => (open = false)} />
		{#if gone.ids.length > 0}
			<div class="undo" role="status">
				<span>{m.worker_jobs_dismissed({ count: gone.ids.length })}</span>
				<Button variant="link" onclick={() => gone.undo()}>{m.user_actions_undo()}</Button>
			</div>
		{/if}
	</Drawer>
{/if}

<style>
	.undo {
		display: flex;
		align-items: center;
		gap: var(--sp-3);
		min-height: 2.75rem;
		padding: 0 var(--sp-3);
		font-size: var(--fs-sm);
		color: var(--text-muted);
	}
</style>
