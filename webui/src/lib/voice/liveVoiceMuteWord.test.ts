import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_VOICE, type VoiceSettings } from '#lib/settings.svelte.ts';
import { LiveVoice, type SocketLike } from './liveVoice.svelte';
import type { SpeechPlayer } from './player';
import type { VadCallbacks } from './vad';

vi.mock('#lib/config', () => ({ wsBase: () => 'ws://x/api/v1' }));

const FRAME_MS = 32;
const WORD_MS = 640;
/** The page's word as the microphone hears it, and the user. */
const ECHO = 0.06;
const USER = 0.2;

async function call(prefs: Partial<VoiceSettings> = {}, { made = true } = {}) {
	const sent: string[] = [];
	let cb: VadCallbacks | null = null;
	let ended: (() => void) | null = null;
	let idle: (idle: boolean) => void = () => {};
	let line: (id: string) => void = () => {};
	const player = {
		playing: false,
		level: 0,
		spot: null,
		unlock: async () => {},
		begin: () => {},
		chunk: () => {},
		end: () => {},
		stop: vi.fn(),
		skip: () => {},
		hold: vi.fn(),
		onLine: (fn: typeof line) => {
			line = fn;
			return () => {};
		},
		onIdleChange: (fn: typeof idle) => {
			idle = fn;
			return () => {};
		}
	};
	const words = {
		playing: false,
		get level() {
			return this.playing ? 0.1 : 0;
		},
		spot: null,
		prepare: vi.fn(),
		say: vi.fn((_word: string, _voice: string, _quiet: boolean, over: () => void) => {
			if (!made) return false;
			words.playing = true;
			ended = over;
			return true;
		}),
		stop: vi.fn(() => {
			if (!words.playing) return;
			words.playing = false;
			ended?.();
		})
	};
	const socket: SocketLike = {
		binaryType: 'blob', readyState: 1, onopen: null, onclose: null, onerror: null, onmessage: null,
		send: (data) => void sent.push(typeof data === 'string' ? JSON.parse(data).type : `audio ${Math.round(data.byteLength / 2)}`),
		close: () => {}
	};
	const play = vi.fn();
	const vad = { start: vi.fn(async () => {}), pause: vi.fn(), destroy: vi.fn() };
	const voice = new LiveVoice({
		connect: () => socket,
		vad: async (c) => {
			cb = c;
			return vad;
		},
		player: player as unknown as SpeechPlayer,
		tones: { unlock: () => {}, play, release: () => {} },
		words,
		wakeLock: async () => () => {},
		prefs: () => ({ ...DEFAULT_VOICE, mode: 'voice', voice: 'juno', ...prefs }),
		chunker: { sampleRate: 1000 }
	});
	/** Until the microphone is open. */
	const opened = () => vi.advanceTimersByTimeAsync(0);
	const says = (msg: object) => socket.onmessage?.({ data: JSON.stringify(msg) } as MessageEvent);
	void voice.start('s');
	socket.onopen?.(new Event('open'));
	says({ type: 'commands' });
	says({ type: 'state', state: 'listening' });
	says({ type: 'resumed', utterances: 0 });
	await vi.advanceTimersByTimeAsync(10);
	sent.length = 0;
	const mic = (ms: number, level: number, prob = level > 0.01 ? 0.95 : 0.01) => {
		for (let i = 0; i < ms / FRAME_MS; i++) {
			vi.advanceTimersByTime(FRAME_MS);
			cb?.onFrame(new Float32Array(FRAME_MS).fill(level), prob);
		}
	};
	return {
		voice, player, words, play, vad, sent, says, mic, opened,
		start: () => cb?.onSpeechStart(),
		end: () => cb?.onSpeechEnd(),
		/** The word sounds to its end, and the microphone hears it. */
		word(echo = ECHO) {
			if (echo) cb?.onSpeechStart();
			mic(WORD_MS, echo);
			words.stop();
			mic(64, echo / 2);
		},
		reads() {
			says({ type: 'state', state: 'speaking' });
			says({ type: 'speak_start', line_id: '1-1', text: 'The build is green.' });
			player.playing = true;
			player.level = 0.1;
			idle(false);
			line('1-1');
		}
	};
}

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

describe('the page says that it is muted or not', () => {
	it('once each time, by the button, a key or the voice, in the voice of the call', async () => {
		const h = await call({ sessions: [{ id: 's', name: 'Work', color: 0, voice: 'ryan' }] });
		expect(h.words.prepare).toHaveBeenCalledWith('ryan');
		const said = () => h.words.say.mock.calls.map(([word, voice]) => `${word} ${voice}`);
		h.voice.toggleMute();
		expect(h.vad.pause, 'at once, not after the word').toHaveBeenCalledTimes(1);
		expect([h.voice.muted, h.words.playing]).toEqual([true, true]);
		h.voice.setMuted(true);
		h.voice.setMuted(false);
		expect(said(), 'not before it hears').toEqual(['muted ryan']);
		await h.opened();
		h.says({ type: 'command', command: 'mute' });
		h.voice.setMuted(true);
		h.voice.setMuted(false);
		await h.opened();
		expect(said()).toEqual(['muted ryan', 'unmuted ryan', 'muted ryan', 'unmuted ryan']);
		expect(h.play).not.toHaveBeenCalled();
	});

	it('sounds instead when it is set so, or the word cannot be had, and else is silent', async () => {
		for (const [prefs, made, tones] of [
			[{ muteCue: 'sound' }, true, ['mute', 'unmute']],
			[{ muteCue: 'say' }, false, ['mute', 'unmute']],
			[{ muteCue: 'none' }, true, []]
		] as [Partial<VoiceSettings>, boolean, string[]][]) {
			const h = await call(prefs, { made });
			h.voice.toggleMute();
			h.voice.toggleMute();
			await h.opened();
			expect(h.play.mock.calls.map(([tone]) => tone)).toEqual(tones);
			expect(h.words.playing).toBe(false);
		}
	});

	it('neither cuts nor covers a reply: over one it only sounds, and one that comes waits for the word', async () => {
		const h = await call();
		h.reads();
		h.voice.toggleMute();
		expect(h.words.say).not.toHaveBeenCalled();
		expect(h.play).toHaveBeenCalledWith('mute', false, 1);
		expect(h.player.stop).not.toHaveBeenCalled();
		const next = await call();
		next.voice.toggleMute();
		expect(next.player.hold).toHaveBeenLastCalledWith(true);
		next.words.stop();
		expect(next.player.hold).toHaveBeenLastCalledWith(false);
	});

	it('is never taken for the user or a command, though the microphone hears it', async () => {
		const h = await call();
		h.voice.toggleMute();
		h.word();
		h.voice.toggleMute();
		await h.opened();
		h.word();
		h.mic(2000, 0);
		h.end();
		expect(h.sent).toEqual([]);
		h.says({ type: 'command', command: 'mute' });
		h.word();
		h.mic(2000, 0);
		h.end();
		h.says({ type: 'command', command: 'unmute' });
		h.word();
		h.mic(2000, 0);
		h.end();
		expect(h.sent.filter((s) => s === 'peek' || s === 'speech_start' || s.startsWith('audio'))).toEqual([]);
		expect([h.voice.muted, h.voice.asleep]).toEqual([false, false]);
	});

	it('what the user says after it is sent, without the word', async () => {
		const h = await call();
		h.voice.toggleMute();
		h.words.stop();
		h.voice.toggleMute();
		await h.opened();
		h.word();
		h.mic(400, 0);
		h.mic(640, USER);
		h.mic(1000, 0);
		h.end();
		expect(h.sent.filter((s) => s === 'speech_start')).toHaveLength(1);
		const audio = Number(h.sent.at(-1)?.split(' ')[1]);
		expect(audio).toBeGreaterThan(1600);
		expect(audio, 'the word is not in it').toBeLessThan(2000);
	});

	it('who talks right away is heard from the first word on, though it still sounds', async () => {
		const h = await call();
		h.voice.toggleMute();
		h.words.stop();
		h.mic(500, 0);
		h.voice.toggleMute();
		await h.opened();
		h.start();
		h.mic(WORD_MS, USER);
		h.words.stop();
		h.mic(960, USER);
		h.mic(1000, 0);
		h.end();
		const audio = Number(h.sent.filter((s) => s.startsWith('audio')).at(-1)?.split(' ')[1]);
		expect(audio).toBeGreaterThanOrEqual(WORD_MS + 960 + 1000);
	});

	it('goes on with what is said right after "unmute", and then only sounds', async () => {
		const h = await call();
		h.says({ type: 'command', command: 'mute' });
		h.words.stop();
		h.mic(1000, 0);
		h.words.say.mockClear();
		h.start();
		h.mic(320, USER);
		h.mic(608, 0);
		h.mic(320, USER);
		h.says({ type: 'command', command: 'unmute' });
		h.mic(640, USER);
		h.mic(600, 0);
		h.end();
		expect(h.words.say).not.toHaveBeenCalled();
		expect(h.play).toHaveBeenCalledWith('unmute', false, 1);
		expect(h.sent.filter((s) => s === 'speech_start')).toHaveLength(1);
	});
});
