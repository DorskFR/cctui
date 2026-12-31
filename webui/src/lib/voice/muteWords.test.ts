import { describe, expect, it, vi } from 'vitest';
import { MuteWords } from './muteWords';

function setup({ away = false } = {}) {
	const audios: { src: string; playbackRate: number; volume: number; currentTime: number; onended: (() => void) | null; pause: () => void }[] = [];
	const world = { away, speed: 1.5 };
	const make = vi.fn(async (text: string, voice: string) => {
		if (world.away) throw new Error('503');
		return new Blob([`${voice} ${text}`]);
	});
	const words = new MuteWords({
		text: (word) => (word === 'muted' ? 'Muted.' : 'Unmuted.'),
		make,
		speed: () => world.speed,
		clip: async (blob) => ({ blob, sound: { levels: [0, 0.2, 0.1], bands: [[0, 0, 0], [0.2, 0, 0], [0.1, 0, 0]] } }),
		createUrl: (blob) => `blob:${blob.size}`,
		createAudio: () => {
			const audio = { src: '', playbackRate: 1, volume: 1, currentTime: 0, onended: null, onerror: null, play: async () => {}, pause: vi.fn() };
			audios.push(audio);
			return audio as never;
		}
	});
	const settle = () => new Promise((r) => setTimeout(r, 0));
	return { words, make, audios, world, settle };
}

describe('MuteWords', () => {
	it('has each word made once for a voice, and says it at once, as fast as the call', async () => {
		const { words, make, audios, settle } = setup();
		words.prepare('juno');
		words.prepare('juno');
		await settle();
		words.prepare('juno');
		expect(make.mock.calls.map(([text, voice]) => `${voice} ${text}`)).toEqual(['juno Muted.', 'juno Unmuted.']);
		const ended = vi.fn();
		expect(words.say('muted', 'juno', false, ended)).toBe(true);
		expect(audios[0]).toMatchObject({ playbackRate: 1.5, volume: 1 });
		expect([words.playing, words.level]).toEqual([true, 0.2]);
		expect(words.spot).toMatchObject({ at: 0, rate: 1.5 });
		audios[0].onended?.();
		expect(ended).toHaveBeenCalledTimes(1);
		expect([words.playing, words.level, words.spot]).toEqual([false, 0, null]);
		words.say('unmuted', 'juno', true, ended);
		expect(audios[1].volume, 'a whisper is answered softly').toBe(0.5);
		expect(make).toHaveBeenCalledTimes(2);
	});

	it('the next word cuts the one that sounds', async () => {
		const { words, audios, settle } = setup();
		words.prepare('');
		await settle();
		const ended = vi.fn();
		words.say('muted', '', false, ended);
		words.say('unmuted', '', false, ended);
		expect(audios[0].pause).toHaveBeenCalled();
		expect(ended).toHaveBeenCalledTimes(1);
		expect(words.playing).toBe(true);
	});

	it('says nothing it does not have yet, and tries again for the next time', async () => {
		const { words, world, make, settle } = setup({ away: true });
		words.prepare('juno');
		await settle();
		expect(words.say('muted', 'juno', false, () => {})).toBe(false);
		world.away = false;
		await settle();
		expect(words.say('muted', 'juno', false, () => {})).toBe(false);
		await settle();
		expect(words.say('muted', 'juno', false, () => {})).toBe(true);
		expect(words.say('muted', 'ryan', false, () => {}), 'another voice').toBe(false);
		expect(make.mock.calls.length).toBeGreaterThan(4);
	});

	it('is over a moment after it should be, though a phone paused it for good', async () => {
		const { words, settle } = setup();
		words.prepare('');
		await settle();
		vi.useFakeTimers();
		const ended = vi.fn();
		words.say('muted', '', false, ended);
		vi.advanceTimersByTime(900);
		expect(words.playing).toBe(true);
		vi.advanceTimersByTime(200);
		expect(words.playing).toBe(false);
		expect(ended).toHaveBeenCalledTimes(1);
		vi.useRealTimers();
	});
});
