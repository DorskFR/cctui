// @vitest-environment happy-dom
import { flushSync } from 'svelte';
import { expect, it, vi } from 'vitest';
import { aloudUntil, playsAloud, soundsAloud, stopAloud } from './playback';

it('stops all that sounds, and tells who draws it', () => {
	const seen: boolean[] = [];
	const end = $effect.root(() => {
		$effect(() => void seen.push(soundsAloud()));
	});
	flushSync();
	const [note, read] = [{}, {}];
	const stops = [note, read].map((source) => vi.fn(() => playsAloud(source, false)));
	playsAloud(note, true, stops[0]);
	playsAloud(read, true, stops[1]);
	flushSync();
	stopAloud();
	flushSync();
	for (const stop of stops) expect(stop).toHaveBeenCalledOnce();
	expect([seen[0], seen.at(-2), seen.at(-1)]).toEqual([false, true, false]);
	end();
});

it('knows when something sounded last, whoever listens', () => {
	const note = {};
	playsAloud(note, true);
	const now = vi.spyOn(Date, 'now').mockReturnValue(5000);
	expect(aloudUntil()).toBe(5000);
	playsAloud(note, false);
	now.mockReturnValue(9000);
	playsAloud(note, false);
	expect(aloudUntil()).toBe(5000);
	now.mockRestore();
});
