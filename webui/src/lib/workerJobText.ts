import type { LostWorkerJob } from '@bindings/LostWorkerJob';
import type { NodeRoom } from '@bindings/NodeRoom';
import type { RerunBlocker } from '@bindings/RerunBlocker';
import { m } from '#lib/paraglide/messages.js';
import { getLocale } from '#lib/paraglide/runtime.js';

/** "14 minutes", "4 hours": the largest unit that still says something. */
export function spanText(secs: number, locale: string = getLocale(), unitDisplay: 'long' | 'short' = 'long'): string {
	const [value, unit] =
		secs < 60 ? [secs, 'second'] : secs < 5400 ? [secs / 60, 'minute'] : [secs / 3600, 'hour'];
	return new Intl.NumberFormat(locale, {
		style: 'unit',
		unit: unit as string,
		unitDisplay,
		maximumFractionDigits: unit === 'hour' ? 1 : 0
	}).format(value as number);
}

export function roomsText(rooms: NodeRoom[], locale: string = getLocale()): string {
	const words = {
		memory: m.worker_job_room_memory(),
		cpu: m.worker_job_room_cpu(),
		disk: m.worker_job_room_disk()
	};
	return new Intl.ListFormat(locale).format(rooms.map((r) => words[r]));
}

export const jobTitle = (job: { name?: string | null; session_id: string }): string =>
	job.name?.trim() || job.session_id.slice(0, 8);

/** What ended the job and after how long, for one line beside others. */
export function endShort(job: Pick<LostWorkerJob, 'end' | 'after_secs' | 'rooms'>): string {
	const span = job.after_secs ? spanText(job.after_secs, getLocale(), 'short') : null;
	const what = {
		out_of_memory: m.worker_job_end_out_of_memory,
		evicted: m.worker_job_end_evicted,
		killed: m.worker_job_end_killed,
		out_of_time: m.worker_job_end_out_of_time,
		crashed: m.worker_job_end_crashed,
		never_started: m.worker_job_end_never_started,
		no_room: m.worker_job_end_no_room
	}[job.end]({ rooms: roomsText(job.rooms ?? []) });
	return span && job.end !== 'never_started' ? m.worker_job_end_timed({ what, span }) : what;
}

/** What the job had already done outside, `null` for the normal case: nothing. */
export function didText({ progress, end }: Pick<LostWorkerJob, 'progress' | 'end'>): string | null {
	if (progress.pushed && progress.posted) return m.worker_job_did_both();
	if (progress.posted) return m.worker_job_had_posted();
	if (progress.pushed) return m.worker_job_did_push();
	return progress.known || end === 'never_started' || end === 'no_room' ? null : m.worker_job_did_unknown();
}

/** The list's one line for all of them. */
export function jobsLine(lost: LostWorkerJob[], waiting: { session_id: string }[]): string {
	const only = lost.length === 1 && waiting.length === 0 ? lost[0] : null;
	if (only) return `${jobTitle(only)} · ${endShort(only)}`;
	return [
		lost.length > 0 ? m.worker_jobs_stopped({ count: lost.length }) : '',
		waiting.length > 0 ? m.worker_jobs_wait({ count: waiting.length }) : ''
	]
		.filter(Boolean)
		.join(' · ');
}

/** Before paid work starts: what is started twice if one of them had acted. */
export function rerunQuestion(jobs: LostWorkerJob[]): string {
	const acted = jobs.filter((j) => j.progress.pushed || j.progress.posted).length;
	const unknown = jobs.filter((j) => !j.progress.known && !j.progress.pushed && !j.progress.posted).length;
	return [
		m.worker_jobs_again_text(),
		acted > 0 ? m.worker_jobs_again_acted({ count: acted }) : '',
		unknown > 0 ? m.worker_jobs_again_unknown({ count: unknown }) : ''
	]
		.filter(Boolean)
		.join(' ');
}

export function blockedText(why: RerunBlocker): string {
	return {
		env: m.worker_job_blocked_env(),
		prompt_truncated: m.worker_job_blocked_prompt(),
		prompt_redacted: m.worker_job_blocked_prompt(),
		payload_too_large: m.worker_job_blocked_prompt()
	}[why];
}
