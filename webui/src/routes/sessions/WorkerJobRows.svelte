<script lang="ts">
	import { Card, Text } from '@dorsk/tsumikit';
	import LostJobCard from '#lib/components/molecules/LostJobCard.svelte';
	import { useWorkerJobAnswers, useWorkerJobs } from '#lib/queries/workerJobs.ts';
	import { roomsText } from '#lib/workerJobText.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { getLocale } from '#lib/paraglide/runtime.js';

	const jobs = useWorkerJobs();
	const answers = useWorkerJobAnswers();
	const lost = $derived(jobs.data?.needs_you ?? []);
	const waiting = $derived(jobs.data?.waiting ?? []);

	const since = (at: string) =>
		new Date(at).toLocaleString(getLocale(), { dateStyle: 'short', timeStyle: 'short' });
</script>

{#if lost.length > 0}
	<section class="rows" aria-label={m.user_actions_heading()} data-journey="section" data-journey-key="lost-jobs">
		<Text weight="semibold">{m.user_actions_heading()}</Text>
		{#each lost as job (job.session_id)}
			<LostJobCard {job} onrerun={answers.runAgain} ondismiss={answers.dismiss} />
		{/each}
	</section>
{/if}
{#if waiting.length > 0}
	<section class="rows" aria-label={m.worker_job_waiting_heading()} data-journey="section" data-journey-key="waiting-jobs">
		<Text weight="semibold">{m.worker_job_waiting_heading()}</Text>
		{#each waiting as job (job.session_id)}
			<Card padding="sm" data-journey="waiting-job">
				<Text weight="semibold">{job.name?.trim() || job.session_id.slice(0, 8)}</Text>
				<Text size="sm" tone="muted">
					{m.worker_job_waiting({ rooms: roomsText(job.rooms), since: since(job.since) })}
				</Text>
			</Card>
		{/each}
	</section>
{/if}

<style>
	.rows {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
	}
</style>
