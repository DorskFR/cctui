import { describe, expect, it } from 'vitest';
import { scheduledEdit } from './scheduledEdit';
import { toLocalInput } from './scheduleTimes';

const now = new Date('2026-12-25T10:00:00Z');
const row = { body: 'log in with [REDACTED:user]', deliver_at: '2026-12-25T12:00:30Z' };
const shownAt = toLocalInput(new Date(row.deliver_at));
const later = new Date('2026-12-26T09:00:00Z');

describe('scheduledEdit', () => {
	it('sends only the time when only the time was changed', () => {
		expect(scheduledEdit(row, row.body, toLocalInput(later), now)).toEqual({
			deliver_at: later.toISOString()
		});
	});

	it('sends only the text when only the text was changed', () => {
		expect(scheduledEdit(row, 'other words', shownAt, now)).toEqual({ body: 'other words' });
	});

	it('has nothing to send when nothing was changed', () => {
		expect(scheduledEdit(row, row.body, shownAt, now)).toEqual({});
	});

	it('refuses an empty text and a time in the past', () => {
		expect(scheduledEdit(row, '  ', shownAt, now)).toBeNull();
		const past = toLocalInput(new Date('2026-12-24T09:00:00Z'));
		expect(scheduledEdit(row, row.body, past, now)).toBeNull();
	});
});
