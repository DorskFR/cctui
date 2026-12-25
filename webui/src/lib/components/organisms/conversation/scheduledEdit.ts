import type { ScheduledMessage } from '#lib/queries/scheduled.ts';
import { parseCustom, toLocalInput } from './scheduleTimes';

/** What an edit of a scheduled message changes; null when it cannot be saved.
 *  A part the user redacted is shown masked, so only text they changed is sent
 *  back. */
export function scheduledEdit(
	row: Pick<ScheduledMessage, 'body' | 'deliver_at'>,
	body: string,
	at: string,
	now: Date
): { body?: string; deliver_at?: string } | null {
	if (!body.trim()) return null;
	const patch: { body?: string; deliver_at?: string } = {};
	if (body !== row.body) patch.body = body;
	if (at !== toLocalInput(new Date(row.deliver_at))) {
		const time = parseCustom(at, now);
		if (!time) return null;
		patch.deliver_at = time.toISOString();
	}
	return patch;
}
