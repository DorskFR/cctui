import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { type AudioLike, RESUME_MS, SpeechPlayer } from './player';

/** A sound the system can take away; `free`: it lets it play. */
class Sound implements AudioLike {
	static free = true;
	static all: Sound[] = [];
	src = '';
	playbackRate = 1;
	ended = false;
	paused = true;
	onended: AudioLike['onended'] = null;
	onerror: AudioLike['onerror'] = null;
	onpause: AudioLike['onpause'] = null;
	constructor() {
		Sound.all.push(this);
	}
	async play() {
		if (!Sound.free) throw new DOMException('interrupted by pause()', 'AbortError');
		this.paused = false;
	}
	pause() {
		this.paused = true;
	}
	taken() {
		this.paused = true;
		this.onpause?.({} as Event);
	}
	end() {
		this.ended = this.paused = true;
		this.onpause?.({} as Event);
		this.onended?.({} as Event);
	}
}

function player(...lines: string[]) {
	const p = new SpeechPlayer({
		mime: () => 'audio/ogg',
		createAudio: () => new Sound(),
		createUrl: () => 'blob:',
		revokeUrl: () => {},
		envelope: async () => null
	});
	const began: string[] = [];
	p.onLine((id) => void began.push(id));
	for (const id of lines) {
		p.begin(id);
		p.chunk(new Uint8Array(2));
		p.end(id);
	}
	return { p, began };
}

beforeEach(() => {
	vi.useFakeTimers();
	Sound.free = true;
	Sound.all = [];
});
afterEach(() => void vi.useRealTimers());

it('reads on once the phone gives the sound back', async () => {
	const { p, began } = player('1', '2');
	Sound.free = false;
	Sound.all[0].taken();
	await vi.advanceTimersByTimeAsync(10 * RESUME_MS);
	expect([p.playing, Sound.all[0].paused, began]).toEqual([true, true, ['1']]);
	Sound.free = true;
	await vi.advanceTimersByTimeAsync(RESUME_MS);
	expect(Sound.all[0].paused).toBe(false);
	Sound.all[0].end();
	expect(began).toEqual(['1', '2']);
	Sound.all[1].end();
	expect(p.playing).toBe(false);
});

it('waits with a line that begins during a phone call, and skips none', async () => {
	Sound.free = false;
	const { began } = player('1', '2');
	await vi.advanceTimersByTimeAsync(5 * RESUME_MS);
	expect(began).toEqual(['1']);
	Sound.free = true;
	await vi.advanceTimersByTimeAsync(RESUME_MS);
	expect(Sound.all[0].paused).toBe(false);
});

it('stays silent when the user stopped it meanwhile', async () => {
	const { p } = player('1');
	Sound.all[0].taken();
	p.stop();
	await vi.advanceTimersByTimeAsync(5 * RESUME_MS);
	expect([p.playing, Sound.all[0].paused]).toEqual([false, true]);
});
