// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import { SvelteMap } from 'svelte/reactivity';
import { WAVE_BARS } from '#lib/voice/dictationSession.svelte.ts';
import VoiceWave from './VoiceWave.svelte';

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
const transforms = () => bars().map((b) => b.style.transform);
const delays = () => bars().map((b) => b.style.animationDelay);

const IDLE_DELAYS = Array.from({ length: WAVE_BARS }, (_, i) => `-${((i * 7) % 10) / 10}s`);
const NONE = Array.from({ length: WAVE_BARS }, () => '');

function expectIdle() {
	expect(wave()?.classList.contains('metered')).toBe(false);
	expect(delays()).toEqual(IDLE_DELAYS);
	expect(transforms()).toEqual(NONE);
}

describe('VoiceWave', () => {
	it('keeps the same bar elements when levels arrive and when they empty again', () => {
		const setLevels = render();
		const before = bars();
		expect(before).toHaveLength(WAVE_BARS);
		const expectSameBars = () => {
			const now = bars();
			expect(now).toHaveLength(WAVE_BARS);
			expect(now.every((b, i) => b === before[i])).toBe(true);
		};

		setLevels([0.5]);
		expectSameBars();
		setLevels([0.5, 0.9]);
		expectSameBars();
		setLevels([]);
		expectSameBars();
	});

	it('staggers the idle animation and sets no height', () => {
		render();
		expectIdle();
	});

	it('scales the newest bars to the levels, with a floor, and drops the stagger', () => {
		const setLevels = render();
		setLevels([0.5, 0.9]);
		expect(wave()?.classList.contains('metered')).toBe(true);
		expect(transforms()).toEqual([
			...Array.from({ length: WAVE_BARS - 2 }, () => 'scaleY(0.08)'),
			'scaleY(0.5)',
			'scaleY(0.9)'
		]);
		expect(delays()).toEqual(NONE);
	});

	it('returns to the idle look once levels empty', () => {
		const setLevels = render();
		setLevels([0.5]);
		setLevels([]);
		expectIdle();
	});
});
