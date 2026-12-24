import { expect, it } from 'vitest';
import { inQuietHours } from './quietHours';

it('knows the quiet hours of the user, also across midnight', () => {
	const night = { start: '22:00', end: '07:30', tz: 'Europe/Paris' };
	const at = (utc: string) => new Date(`2026-01-10T${utc}:00Z`);
	expect(inQuietHours(night, at('21:00'))).toBe(true);
	expect(inQuietHours(night, at('20:59'))).toBe(false);
	expect(inQuietHours(night, at('06:29'))).toBe(true);
	expect(inQuietHours(night, at('06:30'))).toBe(false);
	expect(inQuietHours({ start: '12:00', end: '13:00', tz: 'UTC' }, at('12:30'))).toBe(true);
	expect(inQuietHours({ start: '12:00', end: '12:00', tz: 'UTC' }, at('12:00'))).toBe(false);
	expect(inQuietHours(null, at('12:00'))).toBe(false);
});
