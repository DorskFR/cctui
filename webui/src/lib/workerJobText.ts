import type { LostWorkerJob } from '@bindings/LostWorkerJob';
import type { NodeRoom } from '@bindings/NodeRoom';
import type { RerunBlocker } from '@bindings/RerunBlocker';
import { m } from '#lib/paraglide/messages.js';
import { getLocale } from '#lib/paraglide/runtime.js';

/** "14 minutes", "4 hours": the largest unit that still says something. */
export function spanText(secs: number, locale: string = getLocale()): string {
	const [value, unit] =
		secs < 60 ? [secs, 'second'] : secs < 5400 ? [secs / 60, 'minute'] : [secs / 3600, 'hour'];
	return new Intl.NumberFormat(locale, {
		style: 'unit',
		unit: unit as string,
		unitDisplay: 'long',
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

/** What ended the job, with how long it had run when that is known. */
export function endText(job: Pick<LostWorkerJob, 'end' | 'after_secs' | 'rooms'>): string {
	const span = job.after_secs != null && job.after_secs > 0 ? spanText(job.after_secs) : null;
	const what = {
		out_of_memory: m.worker_job_end_out_of_memory,
		evicted: m.worker_job_end_evicted,
		killed: m.worker_job_end_killed,
		out_of_time: m.worker_job_end_out_of_time,
		crashed: m.worker_job_end_crashed
	};
	if (job.end === 'never_started') return m.worker_job_end_never_started();
	if (job.end === 'no_room')
		return m.worker_job_end_no_room({ rooms: roomsText(job.rooms ?? []), span: span ?? '' });
	return span
		? m.worker_job_end_timed({ what: what[job.end](), span })
		: m.worker_job_end_plain({ what: what[job.end]() });
}

export function progressText({ end, progress }: Pick<LostWorkerJob, 'end' | 'progress'>): string {
	if (progress.pushed && progress.posted) return m.worker_job_did_both();
	if (progress.posted) return m.worker_job_had_posted();
	if (progress.pushed) return m.worker_job_did_push();
	if (!progress.known) return m.worker_job_did_unknown();
	return end === 'never_started' || end === 'no_room'
		? m.worker_job_did_not_begin()
		: m.worker_job_did_nothing_seen();
}

export function rerunText({ progress }: Pick<LostWorkerJob, 'progress'>): string {
	return progress.posted ? m.worker_job_run_again_posted() : m.worker_job_run_again();
}

export function blockedText(why: RerunBlocker): string {
	return {
		env: m.worker_job_blocked_env(),
		prompt_truncated: m.worker_job_blocked_prompt(),
		prompt_redacted: m.worker_job_blocked_prompt(),
		payload_too_large: m.worker_job_blocked_prompt()
	}[why];
}
