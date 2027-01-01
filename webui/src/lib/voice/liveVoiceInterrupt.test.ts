import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_VOICE, type VoiceSettings } from '#lib/settings.svelte.ts';
import { EchoGuard } from './echoGuard';
import { measure } from './envelope';
import { LiveVoice, type SocketLike } from './liveVoice.svelte';
import { rms } from './pcm';
import type { SpeechPlayer } from './player';
import { FRAME, heardIn, RATE, speechLike } from './speechLike.fixture';
import type { VadCallbacks } from './vad';

vi.mock('#lib/config', () => ({ wsBase: () => 'ws://x/api/v1' }));

const FRAME_MS = 32;
type Msg = { type: string; [field: string]: unknown };

/** A call in which a reply can be read. Nobody listens for "mute" unless asked to. */
async function call(prefs: Partial<VoiceSettings> = {}, { knows = true, sampleRate = 1000 } = {}) {
	const elsewhere = { until: 0 };
	const voicePrefs = { ...DEFAULT_VOICE, mode: 'voice' as const, bargeIn: true, voiceMute: false, ...prefs };
	const sent: Msg[] = [];
	let cb: VadCallbacks | null = null;
	let line: (id: string) => void = () => {};
	let idle: (idle: boolean) => void = () => {};
	const player = {
		playing: false,
		level: 0,
		spot: null as unknown,
		unlock: async () => {},
		begin: () => {},
		chunk: () => {},
		end: () => {},
		stop: vi.fn(() => {
			player.playing = false;
			player.level = 0;
			idle(true);
		}),
		skip: () => {},
		hold: () => {},
		onLine: (fn: typeof line) => {
			line = fn;
			return () => {};
		},
		onIdleChange: (fn: typeof idle) => {
			idle = fn;
			return () => {};
		}
	};
	const socket: SocketLike = {
		binaryType: 'blob',
		readyState: 0,
		onopen: null,
		onclose: null,
		onerror: null,
		onmessage: null,
		send: (data) => void sent.push(typeof data === 'string' ? JSON.parse(data) : { type: 'audio', ms: (data.byteLength / 2 / sampleRate) * 1000 }),
		close: () => {}
	};
	const voice = new LiveVoice({
		connect: () => socket,
		vad: async (c) => {
			cb = c;
			return { start: async () => {}, pause: () => {}, destroy: () => {} };
		},
		player: player as unknown as SpeechPlayer,
		wakeLock: async () => () => {},
		prefs: () => voicePrefs,
		elsewhereUntil: () => elsewhere.until,
		chunker: { sampleRate }
	});
	const says = (msg: Msg) => socket.onmessage?.({ data: JSON.stringify(msg) } as MessageEvent);
	void voice.start('s');
	socket.readyState = 1;
	socket.onopen?.(new Event('open'));
	says({ type: 'commands' });
	if (knows) says({ type: 'stop_words' });
	says({ type: 'state', state: 'listening' });
	says({ type: 'resumed', utterances: 0 });
	await vi.advanceTimersByTimeAsync(10);
	const frame = (samples: Float32Array, prob: number) => {
		vi.advanceTimersByTime(FRAME_MS);
		cb?.onFrame(samples, prob);
	};
	return {
		voice,
		prefs: voicePrefs,
		elsewhere,
		player,
		says,
		frame,
		sent,
		start: () => cb?.onSpeechStart(),
		end: () => cb?.onSpeechEnd(),
		types: () => sent.map((m) => m.type).filter((t) => !['ping', 'played'].includes(t)),
		/** `ms` of microphone, `level` loud. */
		mic(ms: number, level: number, prob = level > 0.01 ? 0.95 : 0.01) {
			for (let i = 0; i < ms / FRAME_MS; i++) frame(new Float32Array(FRAME_MS * (sampleRate / 1000)).fill(level), prob);
		},
		reads(text = 'The build is green.', level = 0.1) {
			says({ type: 'state', state: 'speaking' });
			says({ type: 'speak_start', line_id: '1-1', text });
			player.playing = true;
			player.level = level;
			idle(false);
			line('1-1');
			sent.length = 0;
		},
		readOut() {
			player.playing = false;
			player.level = 0;
			says({ type: 'state', state: 'listening' });
			idle(true);
		}
	};
}
type Call = Awaited<ReturnType<typeof call>>;

const USER = 0.2;
const stopped = (h: Call) => h.types().includes('interrupt');

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

describe('talking over a reply', () => {
	/** How long the user talks until it stops, once the echo is known. */
	async function takes(prefs: Partial<VoiceSettings>, echo = 0, level = USER) {
		const h = await call(prefs);
		h.reads();
		h.mic(1500, echo);
		h.start();
		for (let ms = FRAME_MS; ms <= 3000; ms += FRAME_MS) {
			h.mic(FRAME_MS, level);
			if (stopped(h)) return ms;
		}
		return null;
	}

	it.each([100, 200, 400, 600, 1000, 2000])('stops it after %d ms, as set', async (bargeInMs) => {
		const ms = await takes({ bargeInMs });
		expect(ms).toBeGreaterThanOrEqual(bargeInMs);
		expect(ms).toBeLessThan(bargeInMs + 2 * FRAME_MS);
	});

	it('takes 0.4 s unless set otherwise', async () => {
		expect(await takes({})).toBe(416);
	});

	it('a gap inside a sentence does not start the count anew, a longer one does', async () => {
		for (const [gap, stops] of [
			[320, true],
			[480, false]
		] as const) {
			const h = await call();
			h.reads();
			h.mic(1500, 0);
			h.start();
			h.mic(320, USER);
			h.mic(gap, 0);
			h.mic(128, USER);
			expect(stopped(h), `${gap} ms`).toBe(stops);
		}
	});

	it('must be louder than the echo, clearly so, or not at all', async () => {
		const ECHO = 0.06;
		for (const [bargeInLevel, level, stops] of [
			['any', ECHO, true],
			['normal', ECHO, false],
			['normal', ECHO * 1.4, true],
			['louder', ECHO * 1.4, false],
			['louder', ECHO * 2, true]
		] as const)
			expect((await takes({ bargeInLevel }, ECHO, level)) !== null, `${bargeInLevel} at ${level}`).toBe(stops);
	});

	it('works over the first reply of a call, with headphones and from its first second', async () => {
		for (const [seed, bargeInLevel] of [
			[1, 'normal'],
			[2, 'normal'],
			[3, 'louder']
		] as const) {
			const h = await call({ bargeInLevel }, { sampleRate: RATE });
			const reply = speechLike(seed, 6);
			const sound = measure(reply, RATE);
			const from = 0.3;
			const mic = heardIn(reply, 0.01, 120, speechLike(seed + 40, 5, 0.13), from);
			h.reads();
			let at = 0;
			for (let n = 0; (n + 1) * FRAME < mic.length && !stopped(h); n++) {
				at = ((n + 1) * FRAME) / RATE;
				const hop = Math.floor(at / 0.02);
				h.player.level = Math.max(...sound.levels.slice(Math.max(0, hop - 12), hop + 2));
				h.player.spot = { sound, at, rate: 1 };
				if (at - FRAME / RATE <= from && at > from) h.start();
				const samples = mic.subarray(n * FRAME, (n + 1) * FRAME);
				h.frame(samples, rms(samples) > 0.01 ? 0.95 : 0.05);
			}
			expect(stopped(h), `${seed}`).toBe(true);
			expect(at - from, `${seed}`).toBeLessThan(3);
			h.mic(2000, 0);
			h.end();
			const heard = h.sent.filter((m) => m.type === 'audio').reduce((ms, m) => ms + Number(m.ms), 0);
			expect(heard, 'the user is sent from their first word').toBeGreaterThan((at - from) * 1000 + 1900);
		}
	});
});

describe('what is sent when the reply stops', () => {
	afterEach(() => void vi.restoreAllMocks());

	/** Ms of the user that are sent when their first words pass for the echo. */
	async function sentAfter(certain: boolean) {
		const h = await call();
		h.reads();
		h.mic(500, 0);
		const verdict = vi.spyOn(EchoGuard.prototype, 'frame').mockReturnValue(false);
		vi.spyOn(EchoGuard.prototype, 'certain', 'get').mockReturnValue(certain);
		h.start();
		h.mic(800, USER);
		expect(stopped(h)).toBe(false);
		verdict.mockReturnValue(true);
		h.mic(416, USER);
		expect(stopped(h)).toBe(true);
		h.end();
		return Number(h.sent.find((m) => m.type === 'audio')?.ms);
	}

	it('holds the first words though they passed for the echo, but not what surely was the echo', async () => {
		expect(await sentAfter(false)).toBeGreaterThanOrEqual(1216);
		expect(await sentAfter(true)).toBeLessThan(700);
	});
});

describe('stop words', () => {
	/** The user says a word over the reply; a moment after its pause the server has heard it. */
	function word(h: Call, said: string | null, ms = 256) {
		h.start();
		h.mic(ms, USER);
		h.mic(320 + 224, 0);
		const asked = h.types().includes('stop_peek');
		if (said) h.says({ type: 'stop', word: said });
		return asked;
	}

	it('asks about a short word over a reply and stops it, shorter than talking over it takes', async () => {
		const h = await call();
		h.reads();
		h.mic(1000, 0);
		expect(word(h, null)).toBe(true);
		expect(h.types()).toEqual(['stop_peek', 'audio']);
		h.says({ type: 'stop', word: 'stop' });
		expect(h.types()).toEqual(['stop_peek', 'audio', 'interrupt']);
		expect(h.player.stop).toHaveBeenCalledTimes(1);
		h.mic(2000, 0);
		h.end();
		expect(h.types(), 'and nothing is said to the session').toEqual(['stop_peek', 'audio', 'interrupt']);
	});

	it('with interrupting off it stops the reading alone: the agent works on', async () => {
		const h = await call({ bargeIn: false });
		h.reads();
		h.mic(1000, 0);
		word(h, 'attends', 480);
		expect(h.player.stop).toHaveBeenCalledTimes(1);
		expect(h.types()).toEqual(['stop_peek', 'audio', 'skip']);
	});

	it('is not sent as a message either when it was loud enough to interrupt by itself', async () => {
		const h = await call();
		h.reads();
		h.mic(1000, 0);
		word(h, 'stop', 512);
		expect(h.types()).toEqual(['interrupt', 'speech_start', 'stop_peek', 'audio', 'speech_drop']);
		h.mic(2000, 0);
		h.end();
		expect(h.types().at(-1)).toBe('speech_drop');
		expect(h.voice.hearing).toBe(false);
	});

	it('leaves the message whole when the user went on after it', async () => {
		const h = await call();
		h.reads();
		h.mic(1000, 0);
		h.start();
		h.mic(512, USER);
		h.mic(320, 0);
		h.mic(320, USER);
		h.says({ type: 'stop', word: 'wait' });
		h.mic(1200, 0);
		h.end();
		expect(h.types()).toEqual(['interrupt', 'speech_start', 'stop_peek', 'audio', 'audio']);
		expect(h.sent.at(-1)?.ms).toBeGreaterThan(2300);
	});

	it('is none when the user goes on, nor in a longer sentence', async () => {
		const h = await call({ bargeIn: false });
		h.reads();
		h.mic(1000, 0);
		word(h, null);
		h.mic(320, USER);
		h.says({ type: 'stop', word: 'stop' });
		expect(h.player.stop).not.toHaveBeenCalled();
		h.mic(3200, USER);
		h.sent.length = 0;
		h.mic(480, 0);
		expect(h.types(), 'longer than any word').toEqual([]);
	});

	it('does not stop on a word the reply itself says, now or a moment ago', async () => {
		const h = await call({ bargeIn: false });
		h.reads('I stop here, the rest can wait.');
		h.mic(1000, 0);
		word(h, 'stop');
		word(h, 'wait');
		expect(h.player.stop).not.toHaveBeenCalled();
		h.reads('The build is green.');
		word(h, 'stop');
		expect(h.player.stop).not.toHaveBeenCalled();
		word(h, 'attends');
		expect(h.player.stop).toHaveBeenCalledTimes(1);
		const later = await call({ bargeIn: false });
		later.reads('I stop here.');
		later.reads('The build is green.');
		later.mic(3200, 0);
		word(later, 'stop');
		expect(later.player.stop).toHaveBeenCalledTimes(1);
	});

	it('while nothing is read it is part of the talk', async () => {
		const h = await call();
		h.sent.length = 0;
		h.start();
		h.mic(320, USER);
		h.mic(400, 0);
		expect(h.types()).toEqual(['speech_start']);
	});

	it('is not asked for without a list, nor of a server from before it, nor while muted', async () => {
		for (const [stopWords, knows] of [
			[[], true],
			[['stop'], false]
		] as [string[], boolean][]) {
			const h = await call({ stopWords, bargeIn: false }, { knows });
			h.reads();
			expect(word(h, null)).toBe(false);
		}
		const h = await call({ bargeIn: false });
		h.reads();
		h.says({ type: 'command', command: 'mute' });
		expect(h.voice.asleep).toBe(true);
		expect(word(h, 'stop')).toBe(false);
		expect(h.player.stop).not.toHaveBeenCalled();
	});

	it('leaves "mute" as it was: asked about half a second after it, by itself', async () => {
		const h = await call({ bargeIn: false, voiceMute: true });
		h.reads();
		h.mic(1000, 0);
		h.start();
		h.mic(256, USER);
		h.mic(320, 0);
		expect(h.types()).toEqual(['stop_peek', 'audio']);
		h.mic(192, 0);
		expect(h.types()).toEqual(['stop_peek', 'audio', 'peek', 'audio']);
		h.says({ type: 'command', command: 'mute' });
		expect(h.voice.asleep).toBe(true);
		expect(h.player.stop).not.toHaveBeenCalled();
	});

	it('are told to the server at the start and again when the list changes', async () => {
		const h = await call({ stopWords: ['basta'], voiceMute: true });
		expect(h.sent.find((m) => m.type === 'mode')).toMatchObject({ stop_words: ['basta'], commands: true });
		h.prefs.stopWords = [];
		h.voice.syncCommands();
		expect(h.sent.at(-1)).toEqual({ type: 'mode', commands: true, stop_words: [] });
	});
});

describe('a reply talked over in vain', () => {
	const report = (h: Call) => h.sent.find((m) => m.type === 'talked_over');

	it('tells the server why, in numbers', async () => {
		const off = await call({ bargeIn: false });
		off.reads();
		off.mic(1500, 0);
		off.start();
		off.mic(1600, USER);
		off.readOut();
		expect(report(off)).toEqual({
			type: 'talked_over', reason: 'off', talked_ms: 1600, counted_ms: 0, needed_ms: 400, heard: 200, reply: 100, echo: 0
		});

		const short = await call({ bargeInMs: 2000 });
		short.reads();
		short.mic(1500, 0);
		short.start();
		short.mic(1600, USER);
		short.mic(2000, 0);
		short.end();
		expect(report(short)).toMatchObject({ reason: 'too_short', talked_ms: 1600, counted_ms: 1600, needed_ms: 2000 });
	});

	it('says when somebody was not loud enough', async () => {
		const h = await call({ bargeInLevel: 'louder' }, { sampleRate: RATE });
		const reply = speechLike(1, 9);
		const sound = measure(reply, RATE);
		const mic = heardIn(reply, 0.7, 120, speechLike(41, 5, 0.05), 3);
		h.reads();
		h.start();
		for (let n = 0; (n + 1) * FRAME < mic.length; n++) {
			const at = ((n + 1) * FRAME) / RATE;
			const hop = Math.floor(at / 0.02);
			h.player.level = Math.max(...sound.levels.slice(Math.max(0, hop - 12), hop + 2));
			h.player.spot = { sound, at, rate: 1 };
			h.frame(mic.subarray(n * FRAME, (n + 1) * FRAME), 0.95);
		}
		h.readOut();
		expect(stopped(h)).toBe(false);
		expect(report(h)).toMatchObject({ reason: 'too_quiet', needed_ms: 400 });
	});

	it('is silent about a short word, a stopped reply and the reply\'s own echo', async () => {
		const quick = await call({ bargeIn: false });
		quick.reads();
		quick.mic(1500, 0);
		quick.start();
		quick.mic(800, USER);
		quick.readOut();
		const done = await call();
		done.reads();
		done.mic(1500, 0);
		done.start();
		done.mic(1600, USER);
		const echo = await call({ bargeIn: false });
		echo.reads();
		echo.start();
		echo.mic(5000, 0.06);
		echo.readOut();
		for (const h of [quick, done, echo]) expect(report(h)).toBeUndefined();
	});
});

describe('what is surely the user and no echo', () => {
	const marks = (h: Call) => h.sent.filter((m) => m.type === 'quiet');
	const heard = (h: Call) => h.sent.filter((m, i) => m.type === 'audio' && h.sent[i - 1]?.type !== 'stop_peek').length;

	/** The user talks for half a second, `after` ms from now. */
	function talks(h: Call, after: number) {
		h.mic(after, 0);
		h.start();
		h.mic(512, USER);
		h.mic(320, 0);
		h.end();
	}

	it('is what is said while nothing is read', async () => {
		const h = await call();
		h.sent.length = 0;
		talks(h, 500);
		expect(h.types()).toEqual(['speech_start', 'quiet', 'audio']);
		expect(marks(h)).toEqual([{ type: 'quiet', after: [] }]);
	});

	it('is not what is said over a reply that stops for it', async () => {
		const h = await call();
		h.reads();
		talks(h, 1000);
		expect(stopped(h)).toBe(true);
		expect([heard(h), marks(h)]).toEqual([1, []]);
		h.says({ type: 'state', state: 'listening' });
		talks(h, 1000);
		expect([heard(h), marks(h).length], 'said again').toEqual([2, 1]);
	});

	it('nor what began over it and went on after its end', async () => {
		for (const bargeIn of [true, false]) {
			const h = await call({ bargeIn });
			h.reads();
			h.mic(1000, 0);
			h.start();
			h.mic(96, USER);
			h.readOut();
			h.mic(1600, USER);
			h.mic(320, 0);
			h.end();
			expect([heard(h), marks(h)], `${bargeIn}`).toEqual([1, []]);
		}
	});

	it('nor what is said in the time of its echo', async () => {
		const h = await call();
		h.reads();
		h.mic(1000, 0);
		h.readOut();
		h.mic(300, 0);
		h.start();
		h.mic(1200, USER);
		h.mic(320, 0);
		h.end();
		expect([heard(h), marks(h)]).toEqual([1, []]);
	});

	it('comes with what was read in the three seconds before', async () => {
		const h = await call();
		for (const [after, read] of [
			[700, ['The build is green.']],
			[4000, []]
		] as const) {
			h.reads();
			h.mic(500, 0);
			h.readOut();
			talks(h, after);
			expect(marks(h)).toEqual([{ type: 'quiet', after: read }]);
		}
	});

	it('is nothing for three seconds after another sound of the page, whose words nobody knows', async () => {
		for (const [after, clean] of [
			[2000, 0],
			[4000, 1]
		] as const) {
			const h = await call();
			h.elsewhere.until = Date.now();
			talks(h, after);
			expect([heard(h), marks(h).length], `${after} ms`).toEqual([1, clean]);
		}
	});

	it('is not what goes on while a reply begins', async () => {
		const h = await call();
		h.start();
		h.mic(512, USER);
		h.reads();
		h.mic(320, USER);
		h.readOut();
		h.mic(320, 0);
		h.end();
		expect([heard(h), marks(h)]).toEqual([1, []]);
	});
});
