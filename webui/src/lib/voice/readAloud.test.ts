import { describe, expect, it } from 'vitest';
import { nextRead, summarizes, SUMMARY_MIN_CHARS } from './readAloud.svelte.ts';

const idle = { key: null, mode: null };
const quickOn = { quickFirst: true, summarizes: true };

describe('read aloud mode', () => {
	it('reads a summary on the first tap', () => {
		expect(nextRead(idle, 'a', 'tap', quickOn)).toBe('quick');
	});

	it('switches to the full text on a second tap while the summary plays', () => {
		expect(nextRead({ key: 'a', mode: 'quick' }, 'a', 'tap', quickOn)).toBe('full');
	});

	it('stops on a tap during the full read', () => {
		expect(nextRead({ key: 'a', mode: 'full' }, 'a', 'tap', quickOn)).toBe('stop');
	});

	it('reads the full text on a long press, idle or during the summary', () => {
		expect(nextRead(idle, 'a', 'hold', quickOn)).toBe('full');
		expect(nextRead({ key: 'a', mode: 'quick' }, 'a', 'hold', quickOn)).toBe('full');
		expect(nextRead({ key: 'a', mode: 'full' }, 'a', 'hold', quickOn)).toBe('stop');
	});

	it('starts afresh on another line than the one playing', () => {
		expect(nextRead({ key: 'b', mode: 'quick' }, 'a', 'tap', quickOn)).toBe('quick');
		expect(nextRead({ key: 'b', mode: 'full' }, 'a', 'tap', quickOn)).toBe('quick');
	});

	it('reads the full text first when the setting is off', () => {
		expect(nextRead(idle, 'a', 'tap', { quickFirst: false, summarizes: true })).toBe('full');
		expect(nextRead({ key: 'a', mode: 'full' }, 'a', 'tap', { quickFirst: false, summarizes: true })).toBe('stop');
	});

	it('goes straight to the full text when there is nothing to summarize', () => {
		expect(nextRead(idle, 'a', 'tap', { quickFirst: true, summarizes: false })).toBe('full');
	});

	it('summarizes only long text with a summary model', () => {
		const long = 'x'.repeat(SUMMARY_MIN_CHARS + 1);
		expect(summarizes(long, true)).toBe(true);
		expect(summarizes(long, false)).toBe(false);
		expect(summarizes('x'.repeat(SUMMARY_MIN_CHARS), true)).toBe(false);
	});
});
