import { expect, it } from 'vitest';
import type { LostWorkerJob } from '@bindings/LostWorkerJob';
import { endShort, roomsText, spanText } from './workerJobText';

const job = (over: object) => ({ after_secs: null, ...over }) as LostWorkerJob;

it('puts ends, spans and shortages in words', () => {
	expect(endShort(job({ end: 'no_room', after_secs: 14400, rooms: ['memory', 'disk'] }))).toBe(
		'No room (memory and disk space) after 4 hr'
	);
	expect(endShort(job({ end: 'evicted' }))).toBe('Taken off its node');
	expect(endShort(job({ end: 'never_started', after_secs: 3 }))).toBe('Never started');
	expect(spanText(40, 'en')).toBe('40 seconds');
	expect(spanText(5400, 'en')).toBe('1.5 hours');
	expect(roomsText(['cpu'], 'en')).toBe('processor time');
});
