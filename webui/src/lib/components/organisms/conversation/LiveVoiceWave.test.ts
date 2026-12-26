// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import LiveVoiceWave from './LiveVoiceWave.svelte';
import { waveHeights } from './voiceWave.testing';

let clock = 0;
let wave: ReturnType<typeof mount>;
const voice = { status: 'listening', muted: false, asleep: false, level: 0 } as const;
const newest = () => waveHeights().at(-1);

/** `ticks` of the wave, each `late` ms after its time. */
function pass(ticks: number, late = 0) {
	for (let i = 0; i < ticks; i++) {
		clock += 80 + late;
		vi.advanceTimersByTime(80);
	}
	flushSync();
}

beforeEach(() => {
	vi.useFakeTimers();
	clock = 0;
	vi.spyOn(performance, 'now').mockImplementation(() => clock);
	wave = mount(LiveVoiceWave, { target: document.body, props: { voice: { ...voice, level: 0.4 } } });
	flushSync();
});
afterEach(() => {
	void unmount(wave);
	vi.restoreAllMocks();
	vi.useRealTimers();
});

it('draws nothing while the page falls behind, and goes on once it keeps up', () => {
	pass(1, 100);
	expect(newest(), 'late: no bar yet').toBeUndefined();
	pass(5);
	expect(newest(), 'still resting').toBeUndefined();
	pass(25);
	expect(newest()).toBeGreaterThan(0.2);
});

it('draws nothing while the page is hidden', () => {
	const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(true);
	pass(5);
	expect(newest()).toBeUndefined();
	hidden.mockReturnValue(false);
	pass(1);
	expect(newest()).toBeGreaterThan(0.2);
});
