<script lang="ts">
	import { Button, Card, Link, Text } from '@dorsk/tsumikit';
	import type { LostWorkerJob } from '@bindings/LostWorkerJob';
	import { errMessage } from '#lib/api.ts';
	import { sessionHref } from '#lib/sessionFailureToast.ts';
	import { blockedText, endText, progressText, rerunText } from '#lib/workerJobText.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		job,
		onrerun,
		ondismiss
	}: {
		job: LostWorkerJob;
		onrerun: (sessionId: string) => Promise<unknown>;
		ondismiss: (sessionId: string) => Promise<unknown>;
	} = $props();

	let busy = $state(false);
	let error = $state<string | null>(null);

	const title = $derived(job.name?.trim() || job.session_id.slice(0, 8));

	async function answer(action: (sessionId: string) => Promise<unknown>) {
		if (busy) return;
		busy = true;
		error = null;
		try {
			await action(job.session_id);
		} catch (e) {
			error = errMessage(e);
		} finally {
			busy = false;
		}
	}
</script>

<Card padding="sm" data-journey="lost-job" data-end={job.end}>
	<div class="body">
		<Text weight="semibold">{title}</Text>
		<Text size="sm">{endText(job)}</Text>
		<Text size="sm" tone={job.progress.posted ? 'warn' : 'muted'}>{progressText(job)}</Text>
		{#if job.detail && job.end !== 'no_room' && job.end !== 'out_of_memory'}
			<Text size="xs" tone="faint">{job.detail}</Text>
		{/if}
		{#if job.rerun_blocked}
			<Text size="sm" tone="muted">{blockedText(job.rerun_blocked)}</Text>
		{/if}
		{#if error}
			<Text size="sm" tone="danger">{error}</Text>
		{/if}
		<div class="answers">
			{#if !job.rerun_blocked}
				<Button size="sm" disabled={busy} onclick={() => answer(onrerun)}>{rerunText(job)}</Button>
			{/if}
			<Button size="sm" variant="ghost" disabled={busy} onclick={() => answer(ondismiss)}>
				{m.dispatch_failed_dismiss()}
			</Button>
			{#if job.has_session}
				<Link href={sessionHref(job.session_id)}>
					<Text as="span" size="sm">{m.sessions_end_open()}</Text>
				</Link>
			{/if}
		</div>
	</div>
</Card>

<style>
	.body {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		min-width: 0;
		overflow-wrap: anywhere;
	}
	.answers {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0 var(--sp-3);
		margin-top: var(--sp-1);
	}
	@media (pointer: coarse) {
		.answers :global(:is(button, a)) {
			display: inline-flex;
			align-items: center;
			min-height: 2.75rem;
		}
	}
</style>
