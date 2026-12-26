import { m } from '#lib/paraglide/messages.js';

/** What a key's sessions can be deleted after, in hours. */
export const PURGE_HOURS = [24, 72, 168, 720] as const;

export function purgeAfter(hours: number): string {
	return hours > 24 && hours % 24 === 0 ? m.client_key_days({ count: hours / 24 }) : m.client_purge_hours({ count: hours });
}

const REASONS: Record<string, () => string> = {
	not_quiet: m.client_purge_why_not_over,
	running: m.client_purge_why_not_over,
	open_prompt: m.client_purge_why_not_over,
	busy: m.client_purge_why_not_over,
	unread: m.client_purge_why_unread,
	person_wrote: m.client_purge_why_person,
	not_recorded: m.client_purge_why_too_old,
	key_changed: m.client_purge_why_too_old,
	pinned: m.client_purge_why_pinned,
	in_use: m.client_purge_why_in_use,
	offspring: m.client_purge_why_offspring,
	key_ended: m.client_purge_why_key,
	not_wanted: m.client_purge_why_key,
	other_harness: m.client_purge_why_not_there,
	other_machine: m.client_purge_why_not_there,
	old_daemon: m.client_purge_why_old_daemon,
	not_supported: m.client_purge_why_not_there
};

/** Why a session stays. A word this page does not know is a finding of the machine. */
export const purgeReason = (reason: string | undefined): string =>
	(REASONS[reason ?? ''] ?? m.client_purge_why_unclear)();
