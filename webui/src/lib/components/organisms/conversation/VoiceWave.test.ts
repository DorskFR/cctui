// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import { SvelteMap } from 'svelte/reactivity';
import { WAVE_BARS } from '#lib/voice/dictationSession.svelte.ts';
import VoiceWave from './VoiceWave.svelte';
import { waveHeights } from './voiceWave.testing';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

function render() {
	const state = new SvelteMap<'levels', number[]>([['levels', []]]);
	comp = mount(VoiceWave, {
		target: document.body,
		props: {
			get levels() {
				return state.get('levels') ?? [];
			}
		}
	});
	flushSync();
	return (levels: number[]) => {
		state.set('levels', levels);
		flushSync();
	};
}

const wave = () => document.querySelector('.wave');
const bars = () => [...document.querySelectorAll<HTMLElement>('.wave i')];
const delays = () => bars().map((b) => b.style.animationDelay);

const IDLE_DELAYS = Array.from({ length: WAVE_BARS }, (_, i) => `-${((i * 7) % 10) / 10}s`);

function expectIdle() {
	expect(wave()?.classList.contains('metered')).toBe(false);
	expect(delays()).toEqual(IDLE_DELAYS);
	expect(waveHeights()).toEqual([]);
}

describe('VoiceWave', () => {
	it('draws every level into the one path it began with', () => {
		const setLevels = render();
		setLevels([0.5]);
		const path = document.querySelector('.wave path');
		setLevels([0.5, 0.9]);
		expect(document.querySelectorAll('.wave path')).toHaveLength(1);
		expect(document.querySelector('.wave path')).toBe(path);
		expect(document.querySelectorAll('.wave [style*="transform"]')).toHaveLength(0);
	});

	it('staggers the idle animation and sets no height', () => {
		render();
		expectIdle();
	});

	it('scales the newest bars to the levels, with a floor, and drops the stagger', () => {
		const setLevels = render();
		setLevels([0.5, 0.9]);
		expect(wave()?.classList.contains('metered')).toBe(true);
		const heights = waveHeights();
		expect(heights).toHaveLength(WAVE_BARS);
		expect(heights.slice(-2).map((h) => h.toFixed(2))).toEqual(['0.50', '0.90']);
		expect(Math.max(...heights.slice(0, -2))).toBeLessThan(0.13);
		expect(bars()).toEqual([]);
	});

	it('returns to the idle look once levels empty', () => {
		const setLevels = render();
		setLevels([0.5]);
		setLevels([]);
		expectIdle();
	});
});
