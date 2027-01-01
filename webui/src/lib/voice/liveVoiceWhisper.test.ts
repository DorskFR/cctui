import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_VOICE } from '#lib/settings.svelte.ts';
import { LiveVoice, type SocketLike } from './liveVoice.svelte';
import type { SpeechPlayer } from './player';
import type { VadCallbacks } from './vad';
import { silentOnNoise } from './whisper';

vi.mock('#lib/config', () => ({ wsBase: () => 'ws://x/api/v1' }));

const RATE = 16_000;
const FRAME = 512;
const FRAME_MS = 32;

/** The room's own noise, and a whisper in it: noise too, in syllables. */
const ROOM = 0.0005;
const WHISPER = 0.01;

let seed = 1;
const noise = () => {
	seed = (seed * 48271) % 2147483647;
	return (seed / 2147483647) * 2 - 1;
};

async function live(mode: 'whisper' | 'voice' = 'whisper', model = 'parakeet') {
	const sent: (string | ArrayBuffer)[] = [];
	const writing: (string | null)[] = [];
	const player = {
		playing: false,
		level: 0,
		unlock: async () => {},
		begin: vi.fn(),
		chunk: vi.fn(),
		end: vi.fn(),
		stop: vi.fn(),
		skip: vi.fn(),
		onLine: () => () => {},
		hold: vi.fn(),
		onIdleChange: () => () => {}
	};
	const socket: SocketLike = {
		binaryType: 'blob',
		readyState: 0,
		onopen: null,
		onclose: null,
		onerror: null,
		onmessage: null,
		send: (d) => void sent.push(d),
		close: () => {}
	};
	let cb = null as VadCallbacks | null;
	const voice = new LiveVoice({
		connect: () => socket,
		vad: async (c) => {
			cb = c;
			return { start: () => {}, pause: () => {}, destroy: () => {} };
		},
		player: player as unknown as SpeechPlayer,
		silentOnNoise: () => silentOnNoise(model),
		writing: (_, id) => void writing.push(id),
		wakeLock: async () => () => {},
		prefs: () => ({ ...DEFAULT_VOICE, mode })
	});
	await voice.start('s');
	socket.readyState = 1;
	socket.onopen?.(new Event('open'));
	await vi.advanceTimersByTimeAsync(0);
	let n = 0;
	/** `ms` of microphone: the room, and `sound` in it, which gets the sample's number. */
	const hear = (ms: number, sound: (i: number) => number = () => 0, prob = 0.01) => {
		for (let t = 0; t < ms; t += FRAME_MS) {
			cb?.onFrame(Float32Array.from({ length: FRAME }, () => ROOM * noise() + sound(n++)), prob);
			vi.advanceTimersByTime(FRAME_MS);
		}
	};
	const kinds = () => sent.filter((d) => typeof d === 'string').map((d) => JSON.parse(d as string).type as string);
	return {
		voice,
		player,
		writing,
		hear,
		cb: () => cb as VadCallbacks,
		/** Seconds of each utterance sent. */
		heard: () => sent.filter((d) => d instanceof ArrayBuffer).map((d) => (d as ArrayBuffer).byteLength / 2 / RATE),
		/** Everything sent, in order. */
		order: () => sent.map((d) => (typeof d === 'string' ? (JSON.parse(d).type as string) : 'audio')),
		said: (type: string) => kinds().filter((k) => k === type).length
	};
}

const whisper = (level = WHISPER) => (i: number) => (i % 4800 < 3200 ? level * noise() : 0);
const tone = (hz: number, level = WHISPER) => (i: number) => level * Math.sin((2 * Math.PI * hz * i) / RATE);

describe('a whisper the detector never scores', () => {
	beforeEach(() => {
		seed = 1;
		vi.useFakeTimers();
	});
	afterEach(() => vi.useRealTimers());

	it('is sent whole, from before its first word, in whisper mode only', async () => {
		for (const mode of ['whisper', 'voice'] as const) {
			const h = await live(mode);
			h.hear(3000);
			h.hear(4000, whisper());
			h.hear(3000);
			if (mode === 'voice') {
				expect(h.heard()).toEqual([]);
				continue;
			}
			expect(h.heard()).toHaveLength(1);
			expect(h.heard()[0]).toBeGreaterThan(6);
		}
	});

	it('is heard as soon as one short word of it', async () => {
		const h = await live();
		h.hear(3000);
		h.hear(260, (_) => WHISPER * noise());
		h.hear(3000);
		expect(h.heard()).toHaveLength(1);
	});

	it('does not begin at a rumble, a tone or a click', async () => {
		for (const [name, ms, sound] of [
			['door', 1000, tone(90, 0.1)],
			['beep', 1000, tone(2800, 0.0007)],
			['click', 96, (_: number) => 0.1 * noise()]
		] as const) {
			const h = await live();
			h.hear(3000);
			h.hear(ms, sound);
			h.hear(3000);
			expect(h.heard(), name).toEqual([]);
		}
	});

	it('is not the dither of a microphone that sends silence', async () => {
		const h = await live();
		const mic = (ms: number, level: number) => {
			for (let t = 0; t < ms; t += FRAME_MS) h.cb().onFrame(Float32Array.from({ length: FRAME }, () => level * noise()), 0);
		};
		mic(3000, 0);
		mic(1000, 0.00003);
		mic(3000, 0);
		expect(h.heard()).toEqual([]);
	});

	it('takes a noise that stays for the room', async () => {
		const h = await live();
		const fan = (_: number) => 0.005 * noise();
		h.hear(10_000);
		h.hear(30_000, fan);
		const before = h.heard().length;
		expect(before).toBeLessThanOrEqual(2);
		h.hear(30_000, fan);
		expect(h.heard()).toHaveLength(before);
		h.hear(2000, (i) => fan(i) + whisper(0.03)(i));
		h.hear(3000, fan);
		expect(h.heard()).toHaveLength(before + 1);
	});

	it('ends after fifteen seconds of noise that comes and goes', async () => {
		for (const prob of [0.01, 0.06]) {
			const h = await live();
			h.hear(3000);
			h.hear(20_000, whisper(), prob);
			expect(h.heard()).toHaveLength(1);
			expect(h.heard()[0]).toBeLessThan(19);
		}
	});

	it('is announced only when it is likely someone, and shows nothing before', async () => {
		for (const [prob, likely] of [
			[0.01, false],
			[0.06, true]
		] as const) {
			const h = await live();
			h.hear(3000);
			h.hear(3000, whisper(), prob);
			expect(h.voice.hearing).toBe(likely);
			expect(h.said('speech_start')).toBe(likely ? 1 : 0);
			h.hear(3000);
			expect(h.heard()).toHaveLength(1);
			expect(h.said('speech_start')).toBe(1);
			expect(h.voice.hearing).toBe(false);
			expect(h.writing.some(Boolean)).toBe(likely);
		}
	});

	it('is sent only when it is likely someone, to a model that would make words of a noise', async () => {
		for (const [prob, sent] of [
			[0.01, 0],
			[0.06, 1]
		] as const) {
			const h = await live('whisper', 'whisper');
			h.hear(3000);
			h.hear(3000, whisper(), prob);
			h.hear(3000);
			expect(h.heard()).toHaveLength(sent);
			expect(h.said('speech_start')).toBe(sent);
			expect(h.said('utterance_end')).toBe(0);
		}
	});

	it('ends no more by level once the detector hears it too', async () => {
		const h = await live();
		h.hear(3000);
		h.hear(1000, whisper());
		h.cb().onSpeechStart();
		h.hear(3000);
		expect(h.heard()).toEqual([]);
		h.cb().onSpeechEnd();
		h.hear(FRAME_MS);
		expect(h.heard()).toHaveLength(1);
	});

	it('sends no part before it is announced, though the detector never lets it end', async () => {
		for (const model of ['parakeet', 'whisper']) {
			const h = await live('whisper', model);
			h.hear(3000);
			h.hear(1000, whisper());
			h.cb().onSpeechStart();
			h.hear(40_000, whisper());
			const told = h.order().filter((k) => ['speech_start', 'part', 'audio', 'utterance_end'].includes(k));
			expect(told).toEqual(model === 'parakeet' ? ['speech_start', 'audio', 'speech_start', 'audio'] : []);
		}
	});

	it('is not announced by one high score, nor while it goes on after the detector', async () => {
		const h = await live();
		h.hear(3000);
		h.hear(1000, whisper());
		h.cb().onSpeechStart();
		h.hear(1000, whisper());
		h.cb().onSpeechEnd();
		h.hear(500, whisper());
		expect(h.voice.hearing).toBe(false);
		expect(h.heard()).toEqual([]);
		h.hear(1700);
		expect(h.heard()).toHaveLength(1);
	});

	it('is kept when the detector heard too little of it', async () => {
		const h = await live();
		h.hear(3000);
		h.cb().onSpeechStart();
		h.hear(2000, whisper());
		h.hear(2000);
		h.cb().onMisfire();
		expect(h.heard()).toHaveLength(1);
		expect(h.said('speech_drop')).toBe(0);
	});

	it('ends where a reply begins, and nothing begins during one', async () => {
		const h = await live();
		h.hear(3000);
		h.hear(1000, whisper());
		h.player.playing = true;
		h.hear(3000, whisper(0.05));
		expect(h.heard()).toHaveLength(1);
		expect(h.heard()[0]).toBeLessThan(4.2);
	});

	it('is heard after a long reply, whose echo was not the room', async () => {
		const h = await live();
		h.hear(3000);
		h.player.playing = true;
		h.hear(12_000, (_) => 0.05 * noise());
		h.player.playing = false;
		h.hear(300);
		h.hear(1500, whisper());
		h.hear(3000);
		expect(h.heard()).toHaveLength(1);
	});

	it('is dropped without a word when the microphone is muted', async () => {
		const h = await live();
		h.hear(3000);
		h.hear(1000, whisper());
		h.voice.toggleMute();
		expect(h.heard()).toEqual([]);
		expect(h.said('speech_drop')).toBe(0);
	});
});
