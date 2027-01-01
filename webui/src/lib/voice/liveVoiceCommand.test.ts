import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { liveLabel } from '#lib/components/organisms/conversation/liveLabel.ts';
import { DEFAULT_VOICE } from '#lib/settings.svelte.ts';
import { LiveVoice, type SocketLike } from './liveVoice.svelte';
import type { SpeechPlayer } from './player';
import type { VadCallbacks } from './vad';

vi.mock('#lib/config', () => ({ wsBase: () => 'ws://x/api/v1' }));

class FakeSocket implements SocketLike {
	binaryType: BinaryType = 'blob';
	readyState = 0;
	onopen: ((ev: Event) => void) | null = null;
	onclose: ((ev: CloseEvent) => void) | null = null;
	onerror: ((ev: Event) => void) | null = null;
	onmessage: ((ev: MessageEvent) => void) | null = null;
	sent: string[] = [];
	send(data: string | ArrayBuffer) {
		const type = typeof data === 'string' ? JSON.parse(data).type : 'audio';
		if (type === 'ping') this.frame({ type: 'pong' });
		else this.sent.push(type);
	}
	open() {
		this.readyState = 1;
		this.onopen?.(new Event('open'));
	}
	close() {}
	frame(msg: object) {
		this.onmessage?.({ data: JSON.stringify(msg) } as MessageEvent);
	}
}

const FRAME_MS = 32;

async function call({ voiceMute = true, knows = true, bargeIn = false } = {}) {
	const sockets: FakeSocket[] = [];
	const heard = { cb: null as VadCallbacks | null };
	const prefs = { ...DEFAULT_VOICE, mode: 'voice' as const, bargeIn, voiceMute };
	let line: (id: string) => void = () => {};
	let idle: (idle: boolean) => void = () => {};
	const player = {
		playing: false,
		level: 0,
		unlock: async () => {},
		begin: () => {},
		chunk: () => {},
		end: () => {},
		stop: vi.fn(),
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
	const play = vi.fn();
	const vad = { start: vi.fn(async () => {}), pause: vi.fn(), destroy: vi.fn() };
	const voice = new LiveVoice({
		connect: () => {
			const s = new FakeSocket();
			sockets.push(s);
			return s;
		},
		vad: async (cb) => {
			heard.cb = cb;
			return vad;
		},
		player: player as unknown as SpeechPlayer,
		tones: { unlock: () => {}, play, release: () => {} },
		wakeLock: async () => () => {},
		prefs: () => prefs,
		chunker: { sampleRate: 1000 }
	});
	const answer = (s: FakeSocket, does: boolean) => {
		if (does) s.frame({ type: 'commands' });
		s.frame({ type: 'state', state: 'listening' });
		s.frame({ type: 'resumed', utterances: 0 });
	};
	void voice.start('s');
	sockets[0].open();
	answer(sockets[0], knows);
	await vi.advanceTimersByTimeAsync(10);
	const sock = () => sockets.at(-1)!;
	sock().sent = [];
	const mic = (ms: number, prob: number) => {
		for (let i = 0; i < ms / FRAME_MS; i++) {
			vi.advanceTimersByTime(FRAME_MS);
			heard.cb?.onFrame(new Float32Array(FRAME_MS).fill(prob > 0.5 ? 0.2 : 0), prob);
		}
	};
	return {
		voice,
		prefs,
		player,
		play,
		vad,
		sockets,
		sock,
		answer,
		cb: () => heard.cb!,
		/** The detector notices speech at once and its end after two seconds. */
		say(ms: number, then = 600) {
			heard.cb?.onSpeechStart();
			mic(ms, 0.9);
			mic(then, 0.01);
		},
		mic,
		speaks(text: string) {
			sock().frame({ type: 'speak_start', line_id: '1-1', text });
			player.playing = true;
			idle(false);
			line('1-1');
		},
		silent() {
			player.playing = false;
			idle(true);
		},
		command: (command: 'mute' | 'unmute') => sock().frame({ type: 'command', command })
	};
}

describe('mute and unmute by voice', () => {
	beforeEach(() => void vi.useFakeTimers());
	afterEach(() => void vi.useRealTimers());

	it('asks about a short word half a second after it, and mutes without a message', async () => {
		const h = await call();
		h.say(400);
		expect(h.sock().sent).toEqual(['speech_start', 'peek', 'audio']);
		h.command('mute');
		expect([h.voice.asleep, h.voice.muted, h.voice.hearing]).toEqual([true, false, false]);
		expect(liveLabel(h.voice)).toBe('Muted, say unmute');
		expect(h.play).toHaveBeenLastCalledWith('mute', false, 1);
		h.cb().onSpeechEnd();
		expect(h.sock().sent.slice(3), 'nothing was said to the session').toEqual(['speech_drop']);
		expect(h.vad.pause, 'the microphone stays open').not.toHaveBeenCalled();
	});

	it('is no command when the sentence goes on, nor in the middle of one', async () => {
		const h = await call();
		h.say(400);
		h.mic(320, 0.9);
		h.command('mute');
		expect(h.voice.asleep).toBe(false);
		h.mic(600, 0.01);
		h.mic(400, 0.9);
		h.mic(600, 0.01);
		expect(h.sock().sent.filter((s) => s === 'peek'), 'only its first words are asked about').toHaveLength(1);
		h.cb().onSpeechEnd();
		expect(h.sock().sent.at(-1), 'the whole sentence is sent').toBe('audio');
	});

	it('while muted sends nothing but short pieces to ask about, and hears "unmute"', async () => {
		const h = await call();
		h.say(400);
		h.command('mute');
		h.cb().onSpeechEnd();
		h.sock().sent = [];
		h.say(6000);
		h.cb().onSpeechEnd();
		expect(h.sock().sent, 'talk is not even asked about').toEqual([]);
		h.say(500);
		expect(h.sock().sent).toEqual(['peek', 'audio']);
		expect([h.voice.level, h.voice.hearing, h.voice.transcript]).toEqual([0, false, '']);
		h.command('unmute');
		expect(h.voice.asleep).toBe(false);
		expect(h.play).toHaveBeenLastCalledWith('unmute', false, 1);
		h.sock().sent = [];
		h.mic(400, 0.9);
		h.mic(2000, 0.01);
		h.cb().onSpeechEnd();
		expect(h.sock().sent, 'what follows is said to the session').toEqual(['speech_start', 'peek', 'audio', 'quiet', 'audio']);
	});

	it('keeps what was begun right after "unmute"', async () => {
		const h = await call();
		h.say(400);
		h.command('mute');
		h.cb().onSpeechEnd();
		h.say(500);
		h.mic(640, 0.9);
		h.sock().sent = [];
		h.command('unmute');
		h.mic(640, 0.9);
		h.cb().onSpeechEnd();
		expect(h.sock().sent).toEqual(['speech_start', 'quiet', 'audio']);
	});

	it('works over a reply without stopping it, but not on words the reply says', async () => {
		const h = await call();
		h.speaks('The build is green.');
		h.say(400);
		expect(h.sock().sent.filter((s) => s !== 'played')).toEqual(['peek', 'audio']);
		h.command('mute');
		expect([h.voice.asleep, h.voice.status]).toEqual([true, 'speaking']);
		expect(h.player.stop).not.toHaveBeenCalled();
		h.cb().onSpeechEnd();
		h.sock().sent = [];
		h.speaks('Say unmute when you are back.');
		h.say(500);
		expect(h.sock().sent.filter((s) => s !== 'played')).toEqual([]);
		h.cb().onSpeechEnd();
		h.silent();
		h.mic(1600, 0.01);
		h.say(500);
		expect(h.sock().sent.filter((s) => s !== 'played')).toEqual(['peek', 'audio']);
	});

	it('a tap is the real mute, and a tap ends either', async () => {
		const h = await call();
		h.voice.toggleMute();
		expect([h.voice.muted, h.voice.asleep]).toEqual([true, false]);
		expect(h.vad.pause).toHaveBeenCalledTimes(1);
		h.command('unmute');
		expect(h.voice.muted, 'only a tap ends it').toBe(true);
		h.voice.toggleMute();
		expect(h.voice.muted).toBe(false);
		h.say(400);
		h.command('mute');
		h.voice.toggleMute();
		expect([h.voice.muted, h.voice.asleep]).toEqual([false, false]);
	});

	it('is off with the setting, and with a server that does not know it', async () => {
		for (const opts of [{ voiceMute: false }, { knows: false }]) {
			const h = await call(opts);
			h.say(400);
			expect(h.sock().sent).toEqual(['speech_start']);
		}
		const h = await call();
		h.say(400);
		h.command('mute');
		h.prefs.voiceMute = false;
		h.voice.syncCommands();
		expect([h.voice.muted, h.voice.asleep], 'nobody would hear "unmute" any more').toEqual([true, false]);
	});

	it('stays muted over a reconnect, for good if the new server cannot hear "unmute"', async () => {
		for (const knows of [true, false]) {
			const h = await call();
			h.say(400);
			h.command('mute');
			h.sock().readyState = 3;
			h.sock().onclose?.({} as CloseEvent);
			await vi.advanceTimersByTimeAsync(2000);
			expect(h.sockets).toHaveLength(2);
			h.sock().open();
			h.answer(h.sock(), knows);
			expect([h.voice.muted, h.voice.asleep]).toEqual([!knows, knows]);
			h.voice.stop();
		}
	});
});
