import type { QuietHours } from '@bindings/QuietHours';

/** Whether `now` lies in the user's quiet hours, which may cross midnight. */
export function inQuietHours(hours: QuietHours | null | undefined, now = new Date()): boolean {
	if (!hours || hours.start === hours.end) return false;
	const at = new Intl.DateTimeFormat('en-GB', {
		timeZone: hours.tz,
		hour: '2-digit',
		minute: '2-digit',
		hourCycle: 'h23'
	}).format(now);
	return hours.start < hours.end ? at >= hours.start && at < hours.end : at >= hours.start || at < hours.end;
}
