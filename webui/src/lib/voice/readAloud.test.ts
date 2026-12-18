import { afterEach, describe, expect, it, vi } from 'vitest';
import { nextRead, read, readAloud, summarizes, SUMMARY_MIN_CHARS, type ReadMode } from './readAloud.svelte.ts';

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

function deferred() {
	let resolve!: (v: 'started' | 'stopped') => void;
	let reject!: (e: unknown) => void;
	const promise = new Promise<'started' | 'stopped'>((res, rej) => {
		resolve = res;
		reject = rej;
	});
	return { promise, resolve, reject };
}

describe('read aloud request', () => {
	afterEach(() => {
		readAloud.key = null;
		readAloud.mode = null;
		readAloud.pending = false;
	});

	const state = () => ({ ...readAloud });

	it('marks the line pending as soon as it is tapped, then playing once audio starts', async () => {
		const speech = deferred();
		const speak = vi.fn((_mode: ReadMode, _onend: () => void) => speech.promise);
		const done = read('a', 'tap', quickOn, speak);
		expect(state()).toEqual({ key: 'a', mode: 'quick', pending: true });
		expect(speak).toHaveBeenCalledWith('quick', expect.any(Function));
		speech.resolve('started');
		await done;
		expect(state()).toEqual({ key: 'a', mode: 'quick', pending: false });
	});

	it('clears the pending read when speech fails', async () => {
		const speech = deferred();
		const done = read('a', 'tap', quickOn, () => speech.promise);
		expect(readAloud.pending).toBe(true);
		speech.reject(new Error('boom'));
		await expect(done).rejects.toThrow('boom');
		expect(state()).toEqual({ key: null, mode: null, pending: false });
	});

	it('cancels a pending read on a second tap', async () => {
		const speech = deferred();
		const speak = vi.fn((_mode: ReadMode, _onend: () => void) => speech.promise);
		const first = read('a', 'tap', quickOn, speak);
		const cancel = read('a', 'tap', quickOn, () => Promise.resolve('stopped'));
		expect(state()).toEqual({ key: null, mode: null, pending: false });
		await cancel;
		speech.resolve('stopped');
		await first;
		expect(state()).toEqual({ key: null, mode: null, pending: false });
		expect(speak).toHaveBeenCalledTimes(1);
	});

	it('stops the pending summary by asking for the same mode again', async () => {
		const speech = deferred();
		const first = read('a', 'tap', quickOn, () => speech.promise);
		const cancel = vi.fn(() => Promise.resolve<'stopped'>('stopped'));
		await read('a', 'tap', quickOn, cancel);
		expect(cancel).toHaveBeenCalledWith('quick', expect.any(Function));
		speech.resolve('stopped');
		await first;
	});

	it('keeps a newer read when an older one settles late', async () => {
		const a = deferred();
		const b = deferred();
		const first = read('a', 'tap', quickOn, () => a.promise);
		const second = read('b', 'tap', quickOn, () => b.promise);
		a.resolve('stopped');
		await first;
		expect(state()).toEqual({ key: 'b', mode: 'quick', pending: true });
		b.resolve('started');
		await second;
		expect(state()).toEqual({ key: 'b', mode: 'quick', pending: false });
	});

	it('switches a pending summary to the full text on a long press', async () => {
		const quick = deferred();
		const full = deferred();
		const first = read('a', 'tap', quickOn, () => quick.promise);
		const second = read('a', 'hold', quickOn, () => full.promise);
		expect(state()).toEqual({ key: 'a', mode: 'full', pending: true });
		quick.resolve('stopped');
		await first;
		expect(readAloud.pending).toBe(true);
		full.resolve('started');
		await second;
		expect(state()).toEqual({ key: 'a', mode: 'full', pending: false });
	});

	it('ends the read when playback finishes', async () => {
		let onend = () => {};
		await read('a', 'tap', quickOn, (_mode, end) => {
			onend = end;
			return Promise.resolve('started');
		});
		expect(readAloud.key).toBe('a');
		onend();
		expect(state()).toEqual({ key: null, mode: null, pending: false });
	});
});
