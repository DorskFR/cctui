// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync } from 'svelte';
import { Attention, PRESENT_MS } from './attention.svelte';
import { markWhileRead } from './readMarks.svelte';

let visible: DocumentVisibilityState = 'visible';
const show = (state: DocumentVisibilityState) => {
	visible = state;
	document.dispatchEvent(new Event('visibilitychange'));
};

describe('read marks', () => {
	let change = $state(0);
	let open = $state.raw<string[]>(['s1']);
	const seen = vi.fn((_ids: string[]) => {});
	let stop: () => void;
	const openNow = () => {
		void change;
		return open;
	};
	const load = () => {
		const attention = new Attention();
		stop = $effect.root(() => markWhileRead(attention, openNow, seen));
		flushSync();
	};
	const arrives = () => flushSync(() => change++);

	beforeEach(() => {
		vi.useFakeTimers();
		visible = 'visible';
		Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => visible });
		open = ['s1'];
		load();
		seen.mockClear();
	});
	afterEach(() => {
		stop();
		vi.useRealTimers();
	});

	it('marks what arrives while somebody is there', () => {
		arrives();
		expect(seen.mock.calls).toEqual([[['s1']]]);
	});

	it('marks nothing in a hidden tab, and once when it is shown again', () => {
		show('hidden');
		arrives();
		arrives();
		flushSync();
		expect(seen).not.toHaveBeenCalled();
		show('visible');
		flushSync();
		expect(seen.mock.calls).toEqual([[['s1']]]);
	});

	it.each(['wheel', 'touchmove', 'keydown', 'pointermove', 'focus'])(
		'holds the mark at an unattended page until the next %s',
		(kind) => {
			vi.advanceTimersByTime(PRESENT_MS);
			arrives();
			expect(seen).not.toHaveBeenCalled();
			window.dispatchEvent(new Event(kind));
			flushSync();
			expect(seen.mock.calls).toEqual([[['s1']]]);
		}
	);

	it('marks nothing in a tab restored in the background until it is shown', () => {
		stop();
		visible = 'hidden';
		load();
		window.dispatchEvent(new Event('focus'));
		arrives();
		expect(seen).not.toHaveBeenCalled();
		show('visible');
		flushSync();
		expect(seen.mock.calls).toEqual([[['s1']]]);
	});

	it('says at once that a tab was hidden, and after a while that nobody is there', () => {
		const attention = new Attention();
		expect(attention.here).toBe(true);
		vi.advanceTimersByTime(PRESENT_MS - 1000);
		window.dispatchEvent(new Event('keydown'));
		vi.advanceTimersByTime(PRESENT_MS - 1);
		expect(attention.here, 'counted from the last key').toBe(true);
		vi.advanceTimersByTime(1);
		expect(attention.here).toBe(false);
		window.dispatchEvent(new Event('pointermove'));
		expect(attention.here).toBe(true);
		show('hidden');
		expect(attention.here).toBe(false);
		show('visible');
		expect(attention.here).toBe(true);
	});

	it('the page scrolling by itself is nobody', () => {
		vi.advanceTimersByTime(PRESENT_MS);
		window.dispatchEvent(new Event('scroll'));
		arrives();
		expect(seen).not.toHaveBeenCalled();
	});

	it('input while present sends nothing by itself', () => {
		window.dispatchEvent(new Event('pointermove'));
		flushSync();
		expect(seen).not.toHaveBeenCalled();
	});

	it('marks a session as it is opened, and none when none is open', () => {
		flushSync(() => (open = ['s1', 's2']));
		expect(seen.mock.calls).toEqual([[['s1', 's2']]]);
		seen.mockClear();
		flushSync(() => (open = []));
		expect(seen).not.toHaveBeenCalled();
	});
});
