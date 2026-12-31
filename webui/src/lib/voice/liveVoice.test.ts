import type { TalkEvent } from './voiceTalk.svelte.ts';
import { flushSync } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_VOICE, type VoiceSettings } from '#lib/settings.svelte.ts';
import type { ChunkerOptions } from './chunker';
import {
	CUT_HEARD_MS_PER_CHAR,
	cutHeardMs,
	DELIVERY_WAIT_MS,
	ECHO_TAIL_MS,
	GIVE_UP_MS,
	HAND_OVER_MS,
	LiveVoice,
	REPLY_GRACE_MS,
	RETRY_MS,
	TONE_MS,
	TRANSCRIPT_WAIT_MS,
	voiceSocketUrl,
	type SocketLike
} from './liveVoice.svelte';
import { type AudioLike, SpeechPlayer } from './player';
import { renderTone, TONES, type VoiceTone } from './tones';
import type { VadCallbacks, VadHandle, VadOptions } from './vad';

vi.mock('#lib/config', () => ({ wsBase: () => 'ws://x/api/v1' }));

const aboutSpeech = (s: string) => s.includes('"speech_');
const aboutConnection = (s: string) => /"type":"(speech_|resume|ping)/.test(s);

class FakeSocket implements SocketLike {
	binaryType: BinaryType = 'blob';
	readyState = 0;
	onopen: ((ev: Event) => void) | null = null;
	onclose: ((ev: CloseEvent) => void) | null = null;
	onerror: ((ev: Event) => void) | null = null;
	onmessage: ((ev: MessageEvent) => void) | null = null;
	/** All but the messages about speech starting and about the connection,
	 *  which only `log` holds. */
	sent: (string | ArrayBuffer)[] = [];
	log: (string | ArrayBuffer)[] = [];
	closed = false;
	bufferedAmount = 0;
	constructor(readonly url: string) {}
	send(data: string | ArrayBuffer) {
		this.log.push(data);
		if (typeof data !== 'string' || !aboutConnection(data)) this.sent.push(data);
	}
	close() {
		this.closed = true;
		this.readyState = 3;
	}
	open() {
		this.readyState = 1;
		this.onopen?.(new Event('open'));
	}
	frame(msg: object | ArrayBuffer) {
		const data = msg instanceof ArrayBuffer ? msg : JSON.stringify(msg);
		this.onmessage?.({ data } as MessageEvent);
	}
	drop() {
		this.readyState = 3;
		this.onclose?.({} as CloseEvent);
	}
	asked(type: string): { type: string; conversation?: string; utterances?: number; heard?: string }[] {
		return this.log
			.filter((s): s is string => typeof s === 'string')
			.map((s) => JSON.parse(s))
			.filter((m) => m.type === type);
	}
	texts(): object[] {
		return this.sent.filter((s): s is string => typeof s === 'string').map((s) => JSON.parse(s));
	}
}

const CUT_HEARD_MS = cutHeardMs(DEFAULT_VOICE.bargeInMs);

/** Each sent frame as its control type or its binary byte length. */
function kinds(sent: (string | ArrayBuffer)[]): (string | number)[] {
	return sent.map((s) => (typeof s === 'string' ? JSON.parse(s).type : s.byteLength));
}

/** One short utterance as the VAD reports it: a frame, then speech start and end. */
function speak(h: { cb: VadCallbacks | null }, samples: number[]) {
	h.cb?.onFrame(new Float32Array(samples), 0.9);
	h.cb?.onSpeechStart();
	h.cb?.onSpeechEnd();
}

const FRAME_MS = 32;

/** `ms` of microphone at one level, in the detector's frames. */
function hears(cb: VadCallbacks | null, ms: number, level: number, prob: number, sampleRate = 1000) {
	for (let i = 0; i < ms / FRAME_MS; i++) {
		cb?.onFrame(new Float32Array((FRAME_MS * sampleRate) / 1000).fill(level), prob);
	}
}

/** Speech over a reply, louder than its echo for long enough to barge in. */
function barge(cb: VadCallbacks | null, sampleRate = 1000) {
	hears(cb, 1200, 0.01, 0.9, sampleRate);
	cb?.onSpeechStart();
	hears(cb, DEFAULT_VOICE.bargeInMs + FRAME_MS, 0.2, 0.9, sampleRate);
}

const CALLS = [
	{ id: 'a', name: 'Work', color: 0 },
	{ id: 'b', name: 'Home', color: 1, voice: 'juno' }
];

function harness(
	opts: {
		vadFails?: boolean;
		bargeIn?: boolean;
		bargeInMs?: number;
		language?: 'auto' | 'en' | 'fr';
		whisper?: boolean;
		chunker?: Partial<ChunkerOptions>;
		playingElsewhere?: () => boolean;
		sentSound?: boolean;
		multi?: boolean;
		voiceOf?: (id: string) => string | undefined;
		moved?: (id: string, name: string) => void;
		talk?: (event: TalkEvent) => void;
		notSent?: () => void;
		signedIn?: () => boolean;
		undelivered?: (id: string, text: string) => void;
		attached?: (id: string) => void;
	} = {}
) {
	let socket: FakeSocket | null = null;
	let cb: VadCallbacks | null = null;
	const opened: { cb: VadCallbacks; opts: VadOptions }[] = [];
	let idle: (idle: boolean) => void = () => {};
	let line: (id: string) => void = () => {};
	const vad = { start: vi.fn(), pause: vi.fn(), destroy: vi.fn() } satisfies VadHandle;
	const player = {
		playing: false,
		get level() {
			return this.playing ? 0.1 : 0;
		},
		unlock: vi.fn(async () => {}),
		begin: vi.fn(),
		chunk: vi.fn(),
		end: vi.fn(),
		stop: vi.fn(),
		skip: vi.fn(),
		onLine: vi.fn((fn: (id: string) => void) => {
			line = fn;
			return () => {};
		}),
		hold: vi.fn(),
		onIdleChange: vi.fn((fn: (idle: boolean) => void) => {
			idle = fn;
			return () => {};
		})
	};
	const pace = { speed: 1 };
	const release = vi.fn();
	const tones = { unlock: vi.fn(), play: vi.fn(), release: vi.fn() };
	const left = vi.fn();
	const voice = new LiveVoice({
		connect: (url) => (socket = new FakeSocket(url)),
		vad: async (c, o) => {
			if (opts.vadFails) throw new Error('mic denied');
			cb = c;
			opened.push({ cb: c, opts: o });
			return vad;
		},
		player: player as unknown as SpeechPlayer,
		speed: () => pace.speed,
		playingElsewhere: opts.playingElsewhere,
		tones,
		left,
		moved: opts.moved,
		voiceOf: opts.voiceOf,
		talk: opts.talk,
		notSent: opts.notSent,
		signedIn: opts.signedIn,
		undelivered: opts.undelivered,
		attached: opts.attached,
		wakeLock: async () => release,
		prefs: () => ({
			...DEFAULT_VOICE,
			voice: 'af_sky',
			bargeIn: opts.bargeIn ?? true,
			bargeInMs: opts.bargeInMs ?? DEFAULT_VOICE.bargeInMs,
			language: opts.language ?? 'auto',
			mode: opts.whisper ? 'whisper' : 'voice',
			sentSound: opts.sentSound ?? true,
			sessions: opts.multi ? CALLS : []
		}),
		chunker: {
			sampleRate: 1000,
			minPartMs: 100,
			pauseMs: 20,
			maxPartMs: 300,
			preRollMs: 50,
			...opts.chunker
		}
	});
	const settle = async () => {
		for (let i = 0; i < 4; i++) await Promise.resolve();
		flushSync();
	};
	return {
		voice,
		vad,
		player,
		tones,
		left,
		release,
		opened,
		settle,
		get socket() {
			return socket as FakeSocket | null;
		},
		get cb() {
			return cb as VadCallbacks | null;
		},
		set speed(v: number) {
			pace.speed = v;
		},
		idle: (v: boolean) => idle(v),
		line: (id: string) => line(id)
	};
}

/** A loop over a real player, recording which lines start playing. */
function realVoice(prefs: Partial<VoiceSettings> = {}) {
	const played: string[] = [];
	const player = new SpeechPlayer({
		mime: () => 'audio/ogg',
		createAudio: () => {
			const a: AudioLike = {
				src: '',
				playbackRate: 1,
				onended: null,
				onerror: null,
				play: async () => {
					if (a.src.startsWith('blob:')) played.push(a.src);
				},
				pause: vi.fn()
			};
			return a;
		},
		createUrl: (blob) => `blob:${blob.size}`,
		revokeUrl: () => {}
	});
	let socket: FakeSocket | null = null;
	let cb: VadCallbacks | null = null;
	const voice = new LiveVoice({
		connect: (url) => (socket = new FakeSocket(url)),
		vad: async (c) => {
			cb = c;
			return { start: vi.fn(), pause: vi.fn(), destroy: vi.fn() };
		},
		player,
		wakeLock: async () => () => {},
		prefs: () => ({ ...DEFAULT_VOICE, bargeIn: true, ...prefs }),
		chunker: { sampleRate: 1000, minPartMs: 100, pauseMs: 20, maxPartMs: 300, preRollMs: 50 }
	});
	return {
		voice,
		played,
		get sock() {
			return socket as FakeSocket;
		},
		get cb() {
			return cb as VadCallbacks;
		},
		async open() {
			await voice.start('sess');
			(socket as FakeSocket).open();
			for (let i = 0; i < 4; i++) await Promise.resolve();
		},
		line(id: string, size: number) {
			const sock = socket as FakeSocket;
			sock.frame({ type: 'speak_start', line_id: id, text: id });
			sock.frame(new Uint8Array(size).buffer);
			sock.frame({ type: 'speak_end', line_id: id });
		}
	};
}

const types = (sock: FakeSocket) => sock.texts().map((m) => (m as { type: string }).type);

describe('LiveVoice', () => {
	beforeEach(() => vi.clearAllMocks());

	it('builds the voice socket url from the session', () => {
		expect(voiceSocketUrl('s 1')).toBe('ws://x/api/v1/ws/voice?session=s%201');
	});

	it('connects, sends the mode, arms the mic and follows server state', async () => {
		const h = harness();
		await h.voice.start('sess');
		expect(h.voice.status).toBe('connecting');
		expect(h.player.unlock).toHaveBeenCalled();
		expect(h.socket?.binaryType).toBe('arraybuffer');

		h.socket?.open();
		await h.settle();
		expect(h.socket?.texts()).toEqual([
			{
				type: 'mode',
				barge_in: true,
				spoken_style: 'brief',
				voice: 'af_sky',
				language: 'auto',
				commands: true,
				stop_words: DEFAULT_VOICE.stopWords
			}
		]);
		expect(h.vad.start).toHaveBeenCalled();
		expect(h.voice.status).toBe('listening');

		h.socket?.frame({ type: 'state', state: 'thinking' });
		expect(h.voice.status).toBe('thinking');
		h.socket?.frame({ type: 'transcript', text: 'hello there' });
		expect(h.voice.transcript).toBe('hello there');
	});

	it('shows warming up while the model loads and still sends an early utterance', async () => {
		const h = harness();
		await h.voice.start('sess');
		h.socket?.open();
		h.socket?.frame({ type: 'state', state: 'warming' });
		await h.settle();
		expect(h.voice.status).toBe('warming');
		expect(h.vad.start).toHaveBeenCalled();
		speak(h, [0.1, 0.2]);
		expect(h.socket?.sent.some((s) => s instanceof ArrayBuffer)).toBe(true);
		h.socket?.frame({ type: 'state', state: 'listening' });
		expect(h.voice.status).toBe('listening');
	});

	it('opens with the language from settings and switches it live', async () => {
		expect(voiceSocketUrl('s', 'fr')).toBe('ws://x/api/v1/ws/voice?session=s&language=fr');
		expect(voiceSocketUrl('s', 'auto')).toBe('ws://x/api/v1/ws/voice?session=s');
		const h = harness({ language: 'fr' });
		await h.voice.start('sess');
		expect(h.socket?.url).toBe('ws://x/api/v1/ws/voice?session=sess&language=fr');
		h.socket?.open();
		await h.settle();
		expect(h.socket?.texts()).toMatchObject([{ type: 'mode', language: 'fr' }]);

		h.voice.setLanguage('fr');
		h.voice.setLanguage('en');
		h.voice.setLanguage('auto');
		expect(h.socket?.texts().slice(1)).toEqual([
			{ type: 'mode', language: 'en' },
			{ type: 'mode', language: 'auto' }
		]);
	});

	it('sends an utterance as pcm16 and routes spoken replies to the player', async () => {
		const h = harness();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();

		speak(h, [0, 0.5, -0.5]);
		expect(h.voice.level).toBe(1);
		const bin = h.socket?.sent.find((s) => s instanceof ArrayBuffer) as ArrayBuffer;
		expect(bin.byteLength).toBe(6);
		expect(new Int16Array(bin)[1]).toBe(0x3fff);
		expect(h.socket?.texts().some((m) => (m as { type: string }).type === 'part')).toBe(false);

		h.socket?.frame({ type: 'speak_start', line_id: '1-1', text: 'Hi.' });
		h.socket?.frame(new Uint8Array([1, 2, 3]).buffer);
		h.socket?.frame({ type: 'speak_end', line_id: '1-1' });
		expect(h.player.begin).toHaveBeenCalledWith('1-1');
		expect(h.player.chunk).toHaveBeenCalledWith(new Uint8Array([1, 2, 3]));
		expect(h.player.end).toHaveBeenCalledWith('1-1');
	});

	it('barges in once speech over a reply is sustained', async () => {
		const h = harness({ bargeInMs: 600 });
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		h.socket?.frame({ type: 'state', state: 'speaking' });

		h.cb?.onSpeechStart();
		for (let i = 0; i < 5; i++) h.cb?.onFrame(new Float32Array(100), 0.9);
		h.cb?.onFrame(new Float32Array(100), 0.5);
		expect(h.player.stop).not.toHaveBeenCalled();
		h.cb?.onFrame(new Float32Array(100), 0.9);
		expect(h.player.stop).toHaveBeenCalled();
		expect(h.socket?.texts().at(-1)).toEqual({ type: 'interrupt' });
		h.cb?.onSpeechEnd();

		h.socket?.frame({ type: 'state', state: 'listening' });
		h.player.stop.mockClear();
		h.cb?.onSpeechStart();
		expect(h.player.stop).not.toHaveBeenCalled();
	});

	it('treats a short burst over a reply or its echo tail as echo: neither cut nor recorded', async () => {
		vi.useFakeTimers();
		try {
			const h = harness();
			await h.voice.start('sess');
			h.socket?.open();
			await h.settle();
			h.socket?.frame({ type: 'state', state: 'speaking' });
			h.idle(false);
			h.player.playing = true;
			const before = h.socket?.sent.length;

			h.cb?.onSpeechStart();
			for (let i = 0; i < 4; i++) h.cb?.onFrame(new Float32Array(100), 0.9);
			h.cb?.onFrame(new Float32Array(100), 0.1);
			for (let i = 0; i < 5; i++) h.cb?.onFrame(new Float32Array(100), 0.9);
			h.cb?.onSpeechEnd();
			expect(h.player.stop).not.toHaveBeenCalled();
			expect(h.socket?.sent.length).toBe(before);

			h.player.playing = false;
			h.idle(true);
			h.socket?.frame({ type: 'state', state: 'listening' });
			speak(h, [0.5, 0.5, 0.5]);
			expect(h.socket?.sent.length).toBe(before);

			vi.advanceTimersByTime(ECHO_TAIL_MS + 1);
			speak(h, [0.5, 0.5, 0.5]);
			expect(h.socket?.sent.some((s) => s instanceof ArrayBuffer)).toBe(true);
			expect(h.player.stop).not.toHaveBeenCalled();
			expect(types(h.socket as FakeSocket)).not.toContain('interrupt');
		} finally {
			vi.useRealTimers();
		}
	});

	async function overReply(opts: Parameters<typeof harness>[0] = {}) {
		const h = harness({ chunker: { maxPartMs: 28_000, minPartMs: 20_000, preRollMs: 800 }, ...opts });
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		h.socket?.frame({ type: 'state', state: 'speaking' });
		h.idle(false);
		h.player.playing = true;
		return { h, sent: () => (h.socket?.sent ?? []).filter((s) => s instanceof ArrayBuffer) };
	}
	const ECHO = 0.06;
	const USER = 0.2;

	it('a barge-in sends the user from their first word, and not the reply before it', async () => {
		const { h, sent } = await overReply();
		h.cb?.onSpeechStart();
		hears(h.cb, 3000, ECHO, 0.9);
		expect(types(h.socket as FakeSocket)).not.toContain('interrupt');
		hears(h.cb, 1600, USER, 0.9);
		expect(types(h.socket as FakeSocket)).toContain('interrupt');
		h.cb?.onSpeechEnd();
		const samples = new Int16Array(sent()[0] as ArrayBuffer);
		const loud = samples.filter((v) => v > 0.1 * 0x7fff).length;
		expect(loud).toBe(1600);
		expect(samples.length - loud).toBeLessThanOrEqual(200);
	});

	it('the echo of a reply, however clear, never cuts it nor is sent', async () => {
		for (const whisper of [false, true]) {
			const { h, sent } = await overReply({ whisper });
			h.cb?.onSpeechStart();
			for (let i = 0; i < 12; i++) hears(h.cb, 500, i % 2 ? ECHO : ECHO / 2, 0.95);
			h.cb?.onSpeechEnd();
			expect(types(h.socket as FakeSocket)).not.toContain('interrupt');
			expect(sent()).toEqual([]);
		}
	});

	it('an answer in the speech the echo had opened is sent alone', async () => {
		vi.useFakeTimers();
		for (const bargeIn of [true, false]) {
			const { h, sent } = await overReply({ bargeIn });
			h.cb?.onSpeechStart();
			hears(h.cb, 3000, ECHO, 0.9);
			h.player.playing = false;
			h.idle(true);
			h.socket?.frame({ type: 'state', state: 'listening' });
			hears(h.cb, 300, ECHO, 0.9);
			vi.advanceTimersByTime(ECHO_TAIL_MS + 1);
			hears(h.cb, 1600, USER, 0.6);
			h.cb?.onSpeechEnd();
			expect(sent()).toHaveLength(1);
			expect([...new Int16Array(sent()[0] as ArrayBuffer)].every((v) => v > 0.1 * 0x7fff)).toBe(true);
		}
		vi.useRealTimers();
	});

	it('does not take a voice note played by the page for the user', async () => {
		vi.useFakeTimers();
		let note = false;
		const h = harness({ playingElsewhere: () => note, chunker: { maxPartMs: 28_000, minPartMs: 20_000 } });
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		const sent = () => (h.socket?.sent ?? []).filter((s) => s instanceof ArrayBuffer).map((b) => b.byteLength / 2);
		h.cb?.onSpeechStart();
		hears(h.cb, 320, USER, 0.9);
		note = true;
		hears(h.cb, 3200, USER, 0.9);
		expect(sent()).toEqual([320]);
		expect(h.voice.paused).toBe(true);
		note = false;
		h.cb?.onSpeechEnd();
		h.cb?.onSpeechStart();
		hears(h.cb, 320, ECHO, 0.9);
		h.cb?.onSpeechEnd();
		expect(sent()).toEqual([320]);
		expect(types(h.socket as FakeSocket)).not.toContain('interrupt');
		vi.useRealTimers();
	});

	it('a muted mic never cuts a reply', async () => {
		const h = harness();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		h.socket?.frame({ type: 'state', state: 'speaking' });
		h.voice.toggleMute();
		barge(h.cb);
		h.cb?.onSpeechEnd();
		expect(h.player.stop).not.toHaveBeenCalled();
		expect(types(h.socket as FakeSocket)).not.toContain('interrupt');
	});

	it('without barge-in, ignores what the mic hears over a reply and its echo tail', async () => {
		vi.useFakeTimers();
		const h = harness({ bargeIn: false });
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		h.socket?.frame({ type: 'state', state: 'speaking' });
		h.idle(false);
		h.player.playing = true;
		const before = h.socket?.sent.length;

		speak(h, [0.5, 0.5, 0.5]);
		expect(h.player.stop).not.toHaveBeenCalled();
		expect(h.socket?.sent.length).toBe(before);

		h.player.playing = false;
		h.idle(true);
		h.socket?.frame({ type: 'state', state: 'listening' });
		speak(h, [0.5, 0.5, 0.5]);
		expect(h.socket?.sent.length).toBe(before);

		vi.advanceTimersByTime(ECHO_TAIL_MS + 1);
		speak(h, [0.5, 0.5, 0.5]);
		expect(h.socket?.sent.some((s) => s instanceof ArrayBuffer)).toBe(true);
		expect(h.socket?.texts().some((m) => (m as { type: string }).type === 'interrupt')).toBe(false);
		vi.useRealTimers();
	});

	it('drops leftover lines of a reply cut by a barge-in', async () => {
		const h = harness();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		h.socket?.frame({ type: 'speak_start', line_id: '1-1', text: 'One.' });
		h.socket?.frame({ type: 'state', state: 'speaking' });

		barge(h.cb);
		h.player.begin.mockClear();
		h.socket?.frame({ type: 'speak_start', line_id: '1-2', text: 'Two.' });
		expect(h.player.begin).not.toHaveBeenCalled();

		h.socket?.frame({ type: 'state', state: 'thinking' });
		h.socket?.frame({ type: 'speak_start', line_id: '2-1', text: 'New.' });
		expect(h.player.begin).toHaveBeenCalledWith('2-1');

		h.voice.interrupt();
		h.socket?.frame({ type: 'speak_start', line_id: '2-2', text: 'Stale.' });
		h.socket?.frame({ type: 'speak_start', line_id: '3-1', text: 'Fresh.' });
		expect(h.player.begin).toHaveBeenCalledTimes(2);
		expect(h.player.begin).toHaveBeenLastCalledWith('3-1');
	});

	it('a barge-in empties the real player queue and the cut reply never resumes', async () => {
		const played: string[] = [];
		const audios: AudioLike[] = [];
		const player = new SpeechPlayer({
			mime: () => 'audio/ogg',
			createAudio: () => {
				const a: AudioLike = {
					src: '',
					playbackRate: 1,
					onended: null,
					onerror: null,
					play: async () => {
						if (a.src.startsWith('blob:')) played.push(a.src);
					},
					pause: vi.fn()
				};
				audios.push(a);
				return a;
			},
			createUrl: (blob) => `blob:${blob.size}`,
			revokeUrl: () => {}
		});
		let socket: FakeSocket | null = null;
		let cb: VadCallbacks | null = null;
		const voice = new LiveVoice({
			connect: (url) => (socket = new FakeSocket(url)),
			vad: async (c) => {
				cb = c;
				return { start: vi.fn(), pause: vi.fn(), destroy: vi.fn() };
			},
			player,
			wakeLock: async () => () => {},
			prefs: () => ({ ...DEFAULT_VOICE, bargeIn: true, replyDelayMs: 0 })
		});
		await voice.start('sess');
		const sock = socket as unknown as FakeSocket;
		sock.open();
		for (let i = 0; i < 4; i++) await Promise.resolve();
		const line = (id: string, size: number) => {
			sock.frame({ type: 'speak_start', line_id: id, text: id });
			sock.frame(new Uint8Array(size).buffer);
			sock.frame({ type: 'speak_end', line_id: id });
		};
		line('1-1', 1);
		line('1-2', 2);
		line('1-3', 3);
		expect(played).toEqual(['blob:1']);

		barge(cb, 16_000);
		expect(player.playing).toBe(false);
		line('1-4', 4);
		audios[0].onended?.(new Event('ended'));
		expect(played).toEqual(['blob:1']);

		line('2-1', 5);
		expect(played).toEqual(['blob:1']);
		(cb as unknown as VadCallbacks).onSpeechEnd();
		expect(played).toEqual(['blob:1', 'blob:5']);
		voice.stop();
	});

	it('streams a long utterance as marked parts and a bare final binary', async () => {
		const h = harness();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		const before = h.socket!.sent.length;
		const frame = (n: number, v: number, prob: number) =>
			h.cb?.onFrame(new Float32Array(n).fill(v), prob);
		frame(10, 0.1, 0.1);
		h.cb?.onSpeechStart();
		for (let i = 0; i < 6; i++) frame(50, 0.2, 0.9);
		frame(20, 0, 0.1);
		frame(30, 0.3, 0.9);
		h.cb?.onSpeechEnd();
		const sent = h.socket!.sent.slice(before);
		expect(kinds(sent)).toEqual(['part', 2 * 310, 'quiet', 2 * 50]);
		const first = new Int16Array(sent[1] as ArrayBuffer);
		expect(first[0]).toBe(Math.floor(0.1 * 0x7fff));
		expect(first[10]).toBe(Math.floor(0.2 * 0x7fff));
	});

	it('sends small parts while the server transcribes live, until told otherwise', async () => {
		const h = harness();
		const utterance = () => {
			const sent = () => h.socket?.sent ?? [];
			const before = sent().length;
			h.cb?.onSpeechStart();
			for (let i = 0; i < 6; i++) h.cb?.onFrame(new Float32Array(50).fill(0.2), 0.9);
			h.cb?.onSpeechEnd();
			return kinds(sent().slice(before));
		};
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		h.socket?.frame({ type: 'listen', part_ms: 100 });
		expect(utterance()).toEqual(['part', 200, 'part', 200, 'part', 200, 'quiet', 'utterance_end']);
		h.socket?.frame({ type: 'listen', part_ms: null });
		expect(utterance()).toEqual(['part', 600, 'quiet', 'utterance_end']);

		h.socket?.frame({ type: 'listen', part_ms: 100 });
		h.voice.stop();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		expect(utterance()).toEqual(['part', 600, 'quiet', 'utterance_end']);
	});

	it('waits for as much speech as the server asks before sending a part at a pause', async () => {
		const h = harness();
		const utterance = () => {
			const sent = () => h.socket?.sent ?? [];
			const before = sent().length;
			h.cb?.onSpeechStart();
			for (let i = 0; i < 3; i++) h.cb?.onFrame(new Float32Array(50).fill(0.2), 0.9);
			h.cb?.onFrame(new Float32Array(50), 0.1);
			h.cb?.onSpeechEnd();
			return kinds(sent().slice(before));
		};
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		expect(utterance()).toEqual(['part', 400, 'quiet', 'utterance_end']);
		h.socket?.frame({ type: 'listen', part_ms: null, min_part_ms: 250 });
		expect(utterance()).toEqual(['quiet', 400]);
		h.socket?.frame({ type: 'listen', part_ms: null, min_part_ms: null });
		expect(utterance()).toEqual(['part', 400, 'quiet', 'utterance_end']);

		h.socket?.frame({ type: 'listen', part_ms: null, min_part_ms: 250 });
		h.voice.stop();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		expect(utterance()).toEqual(['part', 400, 'quiet', 'utterance_end']);
	});

	it('closes a streamed utterance with utterance_end when speech ends on a flush', async () => {
		const h = harness();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		const before = h.socket!.sent.length;
		h.cb?.onSpeechStart();
		for (let i = 0; i < 6; i++) h.cb?.onFrame(new Float32Array(50).fill(0.2), 0.9);
		h.cb?.onSpeechEnd();
		const sent = h.socket!.sent.slice(before);
		expect(kinds(sent)).toEqual(['part', 600, 'quiet', 'utterance_end']);
	});

	it('a misfire sends nothing and leaves nothing for the next utterance', async () => {
		const h = harness();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		const before = h.socket!.sent.length;
		h.cb?.onFrame(new Float32Array(5).fill(0.5), 0.9);
		h.cb?.onSpeechStart();
		h.cb?.onMisfire();
		expect(h.socket!.sent.length).toBe(before);
		speak(h, [0.1, 0.1]);
		const bin = h.socket!.sent.at(-1) as ArrayBuffer;
		expect(bin.byteLength).toBe(4);
	});

	it('mute pauses the vad and drops utterances', async () => {
		const h = harness();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		h.voice.toggleMute();
		expect(h.vad.pause).toHaveBeenCalled();
		speak(h, [0.1]);
		expect(h.socket?.sent.some((s) => s instanceof ArrayBuffer)).toBe(false);
		expect(h.voice.level).toBe(0);
		h.voice.toggleMute();
		expect(h.vad.start).toHaveBeenCalledTimes(2);
	});

	it('stop tears everything down and releases the wake lock', async () => {
		const h = harness();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		h.voice.stop();
		expect(h.voice.status).toBe('off');
		expect(h.socket?.closed).toBe(true);
		expect(h.vad.destroy).toHaveBeenCalled();
		expect(h.player.stop).toHaveBeenCalled();
		expect(h.release).toHaveBeenCalled();
	});

	it('a dropped socket is brought back, a mic failure is an error', async () => {
		const h = harness();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		h.socket?.drop();
		expect(h.voice.status).toBe('reconnecting');
		expect(h.vad.destroy).not.toHaveBeenCalled();

		const bad = harness({ vadFails: true });
		await bad.voice.start('sess');
		bad.socket?.open();
		await bad.settle();
		expect(bad.voice.status).toBe('error');
		expect(bad.voice.error).toBe('mic denied');
		expect(bad.socket?.closed).toBe(true);
	});

	it('surfaces server errors without leaving the loop', async () => {
		const h = harness();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		h.socket?.frame({ type: 'error', message: 'speech service unreachable' });
		expect(h.voice.error).toBe('speech service unreachable');
		expect(h.voice.status).toBe('listening');
		h.socket?.frame({ type: 'transcript', text: 'heard again' });
		expect(h.voice.error).toBeNull();
	});

	it('Send now sends what was heard so far and ignores the rest of that speech', async () => {
		const h = harness();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		const sock = h.socket as FakeSocket;
		const before = sock.sent.length;
		h.voice.sendNow();
		expect(sock.sent.length).toBe(before);

		h.cb?.onSpeechStart();
		expect(h.voice.hearing).toBe(true);
		h.cb?.onFrame(new Float32Array(30).fill(0.2), 0.9);
		h.cb?.onFrame(new Float32Array(30).fill(0.2), 0.9);
		h.voice.sendNow();
		expect(kinds(sock.sent.slice(before))).toEqual(['quiet', 120, 'send_now']);
		expect(h.voice.hearing).toBe(false);

		h.cb?.onFrame(new Float32Array(30).fill(0.2), 0.9);
		h.cb?.onSpeechEnd();
		expect(sock.sent.length).toBe(before + 3);
		sock.frame({ type: 'transcript', text: 'hello there' });
		expect(h.voice.status).toBe('thinking');

		speak(h, [0.1, 0.1]);
		const next = sock.sent.slice(before + 3);
		expect(kinds(next)).toEqual(['quiet', 64]);
		expect(next[1]).toBeInstanceOf(ArrayBuffer);
	});

	it('plays replies at the speed setting without asking the server for it', async () => {
		const audios: AudioLike[] = [];
		const sockets: FakeSocket[] = [];
		const player = new SpeechPlayer({
			mime: () => 'audio/ogg',
			speed: () => 1.5,
			createAudio: () => {
				const a: AudioLike = {
					src: '',
					playbackRate: 1,
					onended: null,
					onerror: null,
					play: async () => {},
					pause: vi.fn()
				};
				audios.push(a);
				return a;
			},
			createUrl: (blob) => `blob:${blob.size}`,
			revokeUrl: () => {}
		});
		const voice = new LiveVoice({
			connect: (url) => {
				const s = new FakeSocket(url);
				sockets.push(s);
				return s;
			},
			vad: async () => ({ start: vi.fn(), pause: vi.fn(), destroy: vi.fn() }),
			player,
			wakeLock: async () => () => {},
			prefs: () => ({ ...DEFAULT_VOICE, speed: 1.5 })
		});
		await voice.start('sess');
		const sock = sockets[0];
		sock.open();
		for (let i = 0; i < 4; i++) await Promise.resolve();
		expect(sock.texts()[0]).toMatchObject({ type: 'mode' });
		expect(sock.texts()[0]).not.toHaveProperty('speed');

		sock.frame({ type: 'speak_start', line_id: '1-1', text: 'Hi.' });
		sock.frame(new Uint8Array(4).buffer);
		sock.frame({ type: 'speak_end', line_id: '1-1' });
		expect(audios.at(-1)?.src).toBe('blob:4');
		expect(audios.at(-1)?.playbackRate).toBe(1.5);
	});

	it('opens the microphone with the end-of-turn pause from the settings', async () => {
		const sockets: FakeSocket[] = [];
		const vad = vi.fn(async () => ({ start: vi.fn(), pause: vi.fn(), destroy: vi.fn() }));
		const voice = new LiveVoice({
			connect: (url) => {
				const s = new FakeSocket(url);
				sockets.push(s);
				return s;
			},
			vad,
			player: { unlock: async () => {}, stop: vi.fn(), onIdleChange: () => () => {} } as unknown as SpeechPlayer,
			wakeLock: async () => () => {},
			prefs: () => ({ ...DEFAULT_VOICE, endOfTurnMs: 3000 })
		});
		await voice.start('sess');
		sockets[0].open();
		for (let i = 0; i < 4; i++) await Promise.resolve();
		expect(vad).toHaveBeenCalledWith(expect.anything(), { endOfTurnMs: 3000, whisper: false });
		voice.stop();
	});

	it('releases a wake lock granted after the loop already stopped', async () => {
		let grant: (r: () => void) => void = () => {};
		const release = vi.fn();
		const voice = new LiveVoice({
			connect: (url) => new FakeSocket(url),
			vad: async () => ({ start: vi.fn(), pause: vi.fn(), destroy: vi.fn() }),
			player: { unlock: async () => {}, stop: vi.fn(), onIdleChange: () => () => {} } as unknown as SpeechPlayer,
			wakeLock: () => new Promise((r) => (grant = r)),
			prefs: () => DEFAULT_VOICE
		});
		const started = voice.start('sess');
		voice.stop();
		grant(release);
		await started;
		expect(release).toHaveBeenCalled();
	});

	it('destroys a microphone that opens after a stop and restart', async () => {
		const sockets: FakeSocket[] = [];
		const grants: ((v: VadHandle) => void)[] = [];
		const vads = [0, 1].map(() => ({ start: vi.fn(), pause: vi.fn(), destroy: vi.fn() }));
		const voice = new LiveVoice({
			connect: (url) => {
				const s = new FakeSocket(url);
				sockets.push(s);
				return s;
			},
			vad: () => new Promise((r) => grants.push(r)),
			player: { unlock: async () => {}, stop: vi.fn(), onIdleChange: () => () => {} } as unknown as SpeechPlayer,
			wakeLock: async () => () => {},
			prefs: () => DEFAULT_VOICE
		});
		await voice.start('sess');
		sockets[0].open();
		voice.stop();
		await voice.start('sess');
		sockets[1].open();
		grants[0](vads[0]);
		grants[1](vads[1]);
		for (let i = 0; i < 4; i++) await Promise.resolve();
		expect(vads[0].destroy).toHaveBeenCalled();
		expect(vads[0].start).not.toHaveBeenCalled();
		expect(vads[1].start).toHaveBeenCalled();
		voice.stop();
		expect(vads[1].destroy).toHaveBeenCalled();
	});
	describe('never speaks over the user', () => {
		beforeEach(() => vi.useFakeTimers());
		afterEach(() => vi.useRealTimers());

		it('holds a reply that lands while the user talks until they stop and the delay passes', async () => {
			const r = realVoice({ replyDelayMs: 800 });
			await r.open();
			r.cb.onSpeechStart();
			r.sock.frame({ type: 'state', state: 'speaking' });
			r.line('1-1', 1);
			expect(r.played).toEqual([]);
			expect(r.voice.status).toBe('listening');

			r.cb.onSpeechEnd();
			vi.advanceTimersByTime(799);
			expect(r.played).toEqual([]);
			vi.advanceTimersByTime(1);
			expect(r.played).toEqual(['blob:1']);
			expect(r.voice.status).toBe('speaking');
			expect(types(r.sock)).not.toContain('skip');
			expect(types(r.sock)).not.toContain('interrupt');
			r.voice.stop();
		});

		it('drops a held reply once the user sends a new message, without cutting the turn', async () => {
			const r = realVoice({ replyDelayMs: 800 });
			await r.open();
			r.cb.onSpeechStart();
			r.line('1-1', 1);
			r.cb.onSpeechEnd();
			r.sock.frame({ type: 'transcript', text: 'and also this' });
			expect(types(r.sock).at(-1)).toBe('skip');
			expect(types(r.sock)).not.toContain('interrupt');

			vi.advanceTimersByTime(5000);
			r.line('1-2', 2);
			expect(r.played).toEqual([]);
			r.line('2-1', 3);
			expect(r.played).toEqual(['blob:3']);
			r.sock.frame({ type: 'transcript', text: 'thanks' });
			expect(types(r.sock).filter((t) => t === 'skip')).toHaveLength(1);
			r.voice.stop();
		});

		it('talking again before a held reply starts neither cuts it nor counts as its echo', async () => {
			for (const bargeIn of [true, false]) {
				const r = realVoice({ replyDelayMs: 800, bargeIn });
				await r.open();
				r.cb.onSpeechStart();
				r.sock.frame({ type: 'state', state: 'speaking' });
				r.line('1-1', 1);
				r.cb.onSpeechEnd();
				vi.advanceTimersByTime(400);

				const before = r.sock.sent.length;
				speak(r, [0.5, 0.5]);
				const sent = r.sock.sent.slice(before);
				expect(sent.some((s) => s instanceof ArrayBuffer), `${bargeIn}`).toBe(true);
				expect(types(r.sock), `${bargeIn}`).not.toContain('interrupt');
				vi.advanceTimersByTime(799);
				expect(r.played, `${bargeIn}`).toEqual([]);
				vi.advanceTimersByTime(1);
				expect(r.played, `${bargeIn}`).toEqual(['blob:1']);
				r.voice.stop();
			}
		});

		it('a reply after the user finished plays at once and survives their next message', async () => {
			const r = realVoice({ replyDelayMs: 800 });
			await r.open();
			speak(r, [0.5, 0.5]);
			vi.advanceTimersByTime(800);
			r.line('1-1', 1);
			expect(r.played).toEqual(['blob:1']);
			r.sock.frame({ type: 'transcript', text: 'go' });
			expect(types(r.sock)).not.toContain('skip');
			r.voice.stop();
		});
	});
});

describe('LiveVoice shown state', () => {
	beforeEach(() => vi.clearAllMocks());

	async function talking() {
		const h = harness();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		return h;
	}

	function reply(h: Awaited<ReturnType<typeof talking>>, ids: string[]) {
		h.socket?.frame({ type: 'state', state: 'speaking' });
		for (const id of ids) {
			h.socket?.frame({ type: 'speak_start', line_id: id, text: id });
			h.socket?.frame(new Uint8Array([1]).buffer);
			h.socket?.frame({ type: 'speak_end', line_id: id });
			if (id === ids[0]) h.idle(false);
		}
		h.socket?.frame({ type: 'state', state: 'listening' });
	}

	it('stays speaking while queued audio plays after the server says listening', async () => {
		const h = await talking();
		reply(h, ['1-1', '1-2', '1-3']);
		expect(h.voice.status).toBe('speaking');
		h.idle(true);
		expect(h.voice.status).toBe('listening');
	});

	it('shows speaking over a server thinking while the reply still plays', async () => {
		const h = await talking();
		reply(h, ['1-1', '1-2']);
		h.socket?.frame({ type: 'state', state: 'thinking' });
		expect(h.voice.status).toBe('speaking');
		h.idle(true);
		expect(h.voice.status).toBe('thinking');
		h.socket?.frame({ type: 'state', state: 'listening' });
		expect(h.voice.status).toBe('listening');
	});

	it('holds thinking between the transcript and the first sentence', async () => {
		vi.useFakeTimers();
		try {
			const h = await talking();
			h.socket?.frame({ type: 'state', state: 'thinking' });
			h.socket?.frame({ type: 'transcript', text: 'why is the sky blue' });
			h.socket?.frame({ type: 'state', state: 'listening' });
			expect(h.voice.status).toBe('thinking');
			vi.advanceTimersByTime(REPLY_GRACE_MS - 1);
			expect(h.voice.status).toBe('thinking');
			reply(h, ['1-1']);
			expect(h.voice.status).toBe('speaking');
			h.idle(true);
			expect(h.voice.status).toBe('listening');
			vi.advanceTimersByTime(REPLY_GRACE_MS);
			expect(h.voice.status).toBe('listening');
		} finally {
			vi.useRealTimers();
		}
	});

	it('shows live partials while the user talks without waiting for a reply', async () => {
		const h = await talking();
		h.socket?.frame({ type: 'listen', part_ms: 100 });
		h.cb?.onSpeechStart();
		for (let i = 0; i < 3; i++) h.cb?.onFrame(new Float32Array(50).fill(0.2), 0.9);
		h.socket?.frame({ type: 'transcript', text: 'why is' });
		expect(h.voice.transcript).toBe('why is');
		expect(h.voice.status).toBe('listening');
		h.cb?.onSpeechEnd();
		h.socket?.frame({ type: 'state', state: 'thinking' });
		h.socket?.frame({ type: 'transcript', text: 'why is the sky blue' });
		h.socket?.frame({ type: 'state', state: 'listening' });
		expect(h.voice.status).toBe('thinking');
	});

	it('falls back to listening when no reply follows the transcript', async () => {
		vi.useFakeTimers();
		try {
			const h = await talking();
			h.socket?.frame({ type: 'transcript', text: 'hm' });
			h.socket?.frame({ type: 'state', state: 'listening' });
			expect(h.voice.status).toBe('thinking');
			vi.advanceTimersByTime(REPLY_GRACE_MS);
			expect(h.voice.status).toBe('listening');

			h.socket?.frame({ type: 'transcript', text: 'again' });
			h.socket?.frame({ type: 'state', state: 'listening' });
			h.socket?.frame({ type: 'error', message: 'agent failed' });
			expect(h.voice.status).toBe('listening');
		} finally {
			vi.useRealTimers();
		}
	});

	it('a barge-in during held playback interrupts and returns to listening', async () => {
		const h = await talking();
		reply(h, ['1-1', '1-2']);
		expect(h.voice.status).toBe('speaking');
		h.player.stop.mockImplementation(() => h.idle(true));
		barge(h.cb);
		expect(h.player.stop).toHaveBeenCalled();
		expect(h.socket?.texts().at(-1)).toEqual({ type: 'interrupt' });
		expect(h.voice.status).toBe('listening');
	});

	it('drains the real player queue before showing listening', async () => {
		const audios: AudioLike[] = [];
		const player = new SpeechPlayer({
			mime: () => 'audio/ogg',
			createAudio: () => {
				const a: AudioLike = {
					src: '',
					playbackRate: 1,
					onended: null,
					onerror: null,
					play: async () => {},
					pause: vi.fn()
				};
				audios.push(a);
				return a;
			},
			createUrl: (blob) => `blob:${blob.size}`,
			revokeUrl: () => {}
		});
		let socket: FakeSocket | null = null;
		const voice = new LiveVoice({
			connect: (url) => (socket = new FakeSocket(url)),
			vad: async () => ({ start: vi.fn(), pause: vi.fn(), destroy: vi.fn() }),
			player,
			wakeLock: async () => () => {},
			prefs: () => ({ ...DEFAULT_VOICE, bargeIn: true })
		});
		await voice.start('sess');
		const sock = socket as unknown as FakeSocket;
		sock.open();
		for (let i = 0; i < 4; i++) await Promise.resolve();
		sock.frame({ type: 'state', state: 'speaking' });
		for (const id of ['1-1', '1-2']) {
			sock.frame({ type: 'speak_start', line_id: id, text: id });
			sock.frame(new Uint8Array(2).buffer);
			sock.frame({ type: 'speak_end', line_id: id });
		}
		sock.frame({ type: 'state', state: 'listening' });
		expect(voice.status).toBe('speaking');
		audios[1].onended?.(new Event('ended'));
		expect(voice.status).toBe('speaking');
		audios[2].onended?.(new Event('ended'));
		expect(voice.status).toBe('listening');
		voice.stop();
	});
});

describe('LiveVoice whisper mode', () => {
	afterEach(() => vi.useRealTimers());

	async function live(opts: Parameters<typeof harness>[0] = {}) {
		const h = harness(opts);
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		h.socket?.frame({ type: 'listen', part_ms: null, min_part_ms: 100 });
		return h;
	}

	/** 250 samples of one sentence, quiet to the detector from the 100th on. */
	function sentence(cb: VadCallbacks | null) {
		cb?.onSpeechStart();
		for (let i = 0; i < 10; i++) cb?.onFrame(new Float32Array(25).fill(0.1), i < 4 ? 0.9 : 0.05);
	}

	const audio = (h: Awaited<ReturnType<typeof live>>) =>
		(h.socket?.sent ?? []).filter((s) => s instanceof ArrayBuffer).map((b) => b.byteLength / 2);

	it('sends a sentence whole, and in parts when off', async () => {
		const on = await live({ whisper: true });
		sentence(on.cb);
		on.cb?.onSpeechEnd();
		expect(audio(on)).toEqual([250]);
		const off = await live();
		sentence(off.cb);
		off.cb?.onSpeechEnd();
		expect(audio(off).length).toBeGreaterThan(1);
	});

	it('switched while live, sends what was heard and reopens the microphone on the new settings', async () => {
		const h = await live();
		expect(h.opened.map((o) => o.opts.whisper)).toEqual([false]);
		h.cb?.onSpeechStart();
		h.cb?.onFrame(new Float32Array(25).fill(0.1), 0.9);
		h.voice.setWhisper(true);
		expect(audio(h)).toEqual([25]);
		expect(h.vad.destroy).toHaveBeenCalledTimes(1);
		await h.settle();
		expect(h.opened.map((o) => o.opts.whisper)).toEqual([false, true]);
		expect(h.voice.status).toBe('listening');
		expect(h.socket?.closed).toBe(false);

		h.opened[0].cb.onSpeechStart();
		h.opened[0].cb.onFrame(new Float32Array(25).fill(0.1), 0.9);
		h.opened[0].cb.onSpeechEnd();
		expect(audio(h)).toEqual([25]);
		sentence(h.cb);
		h.cb?.onSpeechEnd();
		expect(audio(h)).toEqual([25, 250]);
	});

	it('leaves the microphone alone when the setting has not changed', async () => {
		const h = await live();
		h.voice.setWhisper(false);
		await h.settle();
		expect(h.opened).toHaveLength(1);
		expect(h.vad.destroy).not.toHaveBeenCalled();
	});

	it('keeps the microphone closed when switched while muted', async () => {
		const h = await live();
		h.voice.toggleMute();
		h.vad.start.mockClear();
		h.vad.pause.mockClear();
		h.voice.setWhisper(true);
		await h.settle();
		expect(h.vad.start).not.toHaveBeenCalled();
		expect(h.vad.pause).toHaveBeenCalled();
	});

	/** `ms` of microphone at a level, in the detector's 25 ms frames. */
	const mic = (h: Awaited<ReturnType<typeof live>>, ms: number, level: number, prob = 0.05) => {
		for (let i = 0; i < ms / 25; i++) h.cb?.onFrame(new Float32Array(25).fill(level), prob);
	};
	const ROOM = 0.004;
	const WHISPERED = 0.03;
	const long = { maxPartMs: 28_000, minPartMs: 3000, pauseMs: 400, preRollMs: 800 };

	it('goes on past the detector while the whisper is still audible, then ends', async () => {
		for (const whisper of [true, false]) {
			const h = await live({ whisper, chunker: long });
			mic(h, 2000, ROOM);
			h.cb?.onSpeechStart();
			mic(h, 3000, WHISPERED);
			h.cb?.onSpeechEnd();
			expect(audio(h).length > 0).toBe(!whisper);
			mic(h, 1000, WHISPERED);
			mic(h, 1000, ROOM);
			expect(h.voice.hearing).toBe(whisper);
			mic(h, 1000, ROOM);
			expect(h.voice.hearing).toBe(false);
			if (whisper) {
				expect(audio(h)).toHaveLength(1);
				expect(audio(h)[0]).toBeGreaterThanOrEqual(2000 + 4000 + 1000);
			}
		}
	});

	it('keeps one sentence when the detector starts again, even for a misfire', async () => {
		for (const again of ['onSpeechEnd', 'onMisfire'] as const) {
			const h = await live({ whisper: true, chunker: long });
			mic(h, 2000, ROOM);
			h.cb?.onSpeechStart();
			mic(h, 3000, WHISPERED);
			h.cb?.onSpeechEnd();
			h.cb?.onSpeechStart();
			mic(h, 500, WHISPERED, 0.2);
			mic(h, 2000, ROOM);
			h.cb?.[again]();
			expect(audio(h)).toHaveLength(1);
			expect(h.voice.hearing).toBe(false);
		}
	});

	it('does not wait on a noise that stays', async () => {
		const h = await live({ whisper: true, chunker: long });
		mic(h, 2000, ROOM);
		h.cb?.onSpeechStart();
		mic(h, 1000, WHISPERED);
		h.cb?.onSpeechEnd();
		mic(h, 7000, WHISPERED);
		expect(h.voice.hearing).toBe(false);
		expect(audio(h)).toHaveLength(1);
	});

	it('keeps three seconds from before the detector fired, but none of a reply', async () => {
		vi.useFakeTimers();
		for (const [whisper, afterReply, ms] of [
			[true, false, 3000],
			[false, false, 800],
			[true, true, 0]
		] as const) {
			const h = await live({ whisper, bargeIn: false, chunker: long });
			if (afterReply) {
				h.idle(false);
				h.player.playing = true;
			}
			mic(h, 5000, ROOM);
			if (afterReply) {
				h.player.playing = false;
				h.idle(true);
			}
			vi.advanceTimersByTime(ECHO_TAIL_MS + 1);
			h.cb?.onSpeechStart();
			h.cb?.onSpeechEnd();
			expect(audio(h)).toEqual(ms ? [ms] : []);
		}
	});

	async function answerAfterReply(whisper: boolean, bargeIn: boolean) {
		vi.useFakeTimers();
		const h = await live({ whisper, bargeIn });
		h.socket?.frame({ type: 'state', state: 'speaking' });
		h.idle(false);
		h.player.playing = true;
		h.cb?.onSpeechStart();
		for (let i = 0; i < 10; i++) h.cb?.onFrame(new Float32Array(25).fill(0.1), 0.2);
		h.player.playing = false;
		h.idle(true);
		h.socket?.frame({ type: 'state', state: 'listening' });
		h.cb?.onFrame(new Float32Array(25).fill(0.1), 0.2);
		expect(h.voice.hearing).toBe(false);
		vi.advanceTimersByTime(ECHO_TAIL_MS + 1);
		for (let i = 0; i < 10; i++) h.cb?.onFrame(new Float32Array(25).fill(0.1), 0.2);
		h.cb?.onSpeechEnd();
		return audio(h);
	}

	it('hears an answer whispered into speech the echo of the reply had opened', async () => {
		for (const bargeIn of [false, true]) {
			const heard = await answerAfterReply(true, bargeIn);
			expect(heard).toHaveLength(1);
			expect(heard[0]).toBeGreaterThanOrEqual(250);
			expect(heard[0]).toBeLessThanOrEqual(300);
			expect(await answerAfterReply(false, bargeIn)).toEqual([]);
		}
	});
});

describe('LiveVoice finish', () => {
	beforeEach(() => vi.useFakeTimers());
	afterEach(() => vi.useRealTimers());

	async function live() {
		const h = harness();
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		return { h, sock: h.socket as FakeSocket };
	}

	it('sends the sentence in progress and keeps the socket until it is delivered', async () => {
		const { h, sock } = await live();
		h.cb?.onSpeechStart();
		h.cb?.onFrame(new Float32Array(25).fill(0.1), 0.9);
		h.voice.finish();
		expect(h.voice.status).toBe('off');
		expect(h.vad.destroy).toHaveBeenCalled();
		expect(kinds(sock.sent).slice(-3)).toEqual([50, 'send_now', 'end']);
		vi.advanceTimersByTime(TRANSCRIPT_WAIT_MS - 1000);
		expect(sock.closed).toBe(false);
		sock.frame({ type: 'transcript', text: 'last words' });
		vi.advanceTimersByTime(DELIVERY_WAIT_MS - 1);
		expect(sock.closed).toBe(false);
		vi.advanceTimersByTime(1);
		expect(sock.closed).toBe(true);
	});

	it('gives up on a transcript that never comes', async () => {
		const { h, sock } = await live();
		speak(h, [0.5, 0.5]);
		h.voice.finish();
		vi.advanceTimersByTime(TRANSCRIPT_WAIT_MS);
		expect(sock.closed).toBe(true);
	});

	it('closes at once when nothing was said, and always on stop', async () => {
		const quiet = await live();
		quiet.h.voice.finish();
		expect(quiet.sock.closed).toBe(true);
		const stopped = await live();
		speak(stopped.h, [0.5, 0.5]);
		stopped.h.voice.stop();
		expect(stopped.sock.closed).toBe(true);
	});

	it('neither plays nor shows what the old socket still sends', async () => {
		const { h, sock } = await live();
		speak(h, [0.5, 0.5]);
		h.voice.finish();
		sock.frame({ type: 'state', state: 'speaking' });
		sock.frame({ type: 'speak_start', line_id: '1-1', text: 'x' });
		sock.frame(new Uint8Array(4).buffer);
		expect(h.player.begin).not.toHaveBeenCalled();
		expect(h.player.chunk).not.toHaveBeenCalled();
		expect(h.voice.status).toBe('off');
	});
});

describe('LiveVoice tells the server when the user talks again', () => {
	const said = (h: ReturnType<typeof harness>) =>
		kinds((h.socket?.log ?? []).filter((s) => typeof s !== 'string' || aboutSpeech(s)));

	async function live() {
		const h = harness({ sentSound: false, chunker: { minPartMs: 5000, maxPartMs: 28_000 } });
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		return h;
	}

	it('says so before the audio, which comes once they stop', async () => {
		const h = await live();
		h.cb?.onSpeechStart();
		expect(said(h)).toEqual(['speech_start']);
		hears(h.cb, 640, 0.2, 0.9);
		h.cb?.onSpeechEnd();
		expect(said(h)).toEqual(['speech_start', 1280]);
	});

	it('takes it back for a false start and when muted mid-speech', async () => {
		const h = await live();
		h.cb?.onSpeechStart();
		h.cb?.onMisfire();
		expect(said(h)).toEqual(['speech_start', 'speech_drop']);
		h.cb?.onSpeechStart();
		h.voice.toggleMute();
		expect(said(h)).toEqual(['speech_start', 'speech_drop', 'speech_start', 'speech_drop']);
	});

	it('says nothing for the echo of a reply', async () => {
		const h = await live();
		h.socket?.frame({ type: 'state', state: 'speaking' });
		h.idle(false);
		h.player.playing = true;
		h.cb?.onSpeechStart();
		hears(h.cb, 1600, 0.06, 0.9);
		h.cb?.onSpeechEnd();
		h.cb?.onMisfire();
		expect(said(h)).toEqual([]);
	});
});

describe('LiveVoice reconnect', () => {
	beforeEach(() => vi.useFakeTimers());
	afterEach(() => vi.useRealTimers());

	async function live() {
		const h = harness({ sentSound: false, chunker: { minPartMs: 5000, maxPartMs: 28_000 } });
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		return h;
	}
	const speech = (h: Awaited<ReturnType<typeof live>>, ms = 640) => {
		h.cb?.onSpeechStart();
		hears(h.cb, ms, 0.2, 0.9);
		h.cb?.onSpeechEnd();
	};
	const back = (h: Awaited<ReturnType<typeof live>>) => {
		vi.advanceTimersByTime(RETRY_MS[0]);
		h.socket?.open();
		return h.socket as FakeSocket;
	};

	it('keeps the microphone and the mute through a lost connection', async () => {
		const h = await live();
		h.voice.setMuted(true);
		const old = h.socket;
		h.socket?.drop();
		expect(h.voice.status).toBe('reconnecting');
		expect(h.voice.active).toBe(true);
		const sock = back(h);
		expect(sock).not.toBe(old);
		expect(sock.texts()).toEqual([expect.objectContaining({ type: 'mode' })]);
		expect(h.voice.status).toBe('listening');
		expect(h.voice.muted).toBe(true);
		h.voice.setMuted(false);
		sock.drop();
		back(h);
		vi.advanceTimersByTime(3000);
		expect(h.opened).toHaveLength(1);
		expect(h.vad.destroy).not.toHaveBeenCalled();
	});

	it('delivers what was said meanwhile, and what the server had not passed on', async () => {
		const h = await live();
		speech(h, 320);
		h.socket?.drop();
		speech(h, 640);
		const sock = back(h);
		expect(kinds(sock.sent).filter((k) => typeof k === 'number')).toEqual([640, 1280]);
	});

	it('does not repeat what the server has passed on', async () => {
		const h = await live();
		speech(h);
		h.socket?.frame({ type: 'delivered', utterances: 1, sent: true });
		h.socket?.drop();
		expect(kinds(back(h).sent)).toEqual(['mode']);
	});

	it('repeats exactly what is undelivered, however busy the agent, over several losses', async () => {
		const h = await live();
		h.socket?.frame({ type: 'state', state: 'thinking' });
		speech(h, 320);
		speech(h, 640);
		h.socket?.frame({ type: 'transcript', text: 'one' });
		h.socket?.frame({ type: 'delivered', utterances: 1, sent: true });
		h.socket?.drop();
		const second = back(h);
		expect(kinds(second.sent)).toEqual(['mode', 'quiet', 1280]);
		speech(h, 960);
		second.frame({ type: 'delivered', utterances: 1, sent: true });
		second.drop();
		const third = back(h);
		expect(kinds(third.sent)).toEqual(['mode', 'quiet', 1920]);
		third.frame({ type: 'delivered', utterances: 1, sent: true });
		third.drop();
		expect(kinds(back(h).sent)).toEqual(['mode']);
	});

	it('tells the next connection that a reply was cut while there was none', async () => {
		const h = await live();
		h.socket?.drop();
		h.voice.stopReading();
		h.voice.interrupt();
		h.voice.stopReading();
		const sock = back(h);
		const cuts = () => types(sock).filter((t) => t === 'interrupt' || t === 'skip');
		expect(cuts()).toEqual(['interrupt']);
		sock.frame({ type: 'speak_start', line_id: '1-1', text: 'Of the reply that was cut.' });
		expect(h.player.begin).not.toHaveBeenCalled();
		sock.frame({ type: 'speak_start', line_id: '2-1', text: 'The next.' });
		expect(h.player.begin).toHaveBeenCalledWith('2-1');
		sock.drop();
		expect(types(back(h))).not.toContain('interrupt');
	});

	it('finishes on the new connection an utterance that began on the old one', async () => {
		const h = harness({ chunker: { minPartMs: 320, pauseMs: 64, maxPartMs: 28_000 } });
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		h.cb?.onSpeechStart();
		hears(h.cb, 320, 0.2, 0.9);
		hears(h.cb, 64, 0.001, 0.01);
		const part = kinds(h.socket?.sent ?? []).slice(1);
		expect(part[0]).toBe('part');
		h.socket?.drop();
		hears(h.cb, 160, 0.2, 0.9);
		h.cb?.onSpeechEnd();
		const sent = kinds(back(h).sent).slice(1);
		expect(sent.slice(0, 2)).toEqual(part);
		expect(sent).toHaveLength(4);
	});

	it('retries on microphone frames alone, as timers barely run with the screen off', async () => {
		const h = await live();
		const old = h.socket;
		h.socket?.drop();
		vi.setSystemTime(Date.now() + RETRY_MS[0]);
		expect(h.socket).toBe(old);
		hears(h.cb, FRAME_MS, 0.001, 0.01);
		expect(h.socket).not.toBe(old);
	});

	it('is stopped for good by the user, and by the server when signed out', async () => {
		const h = await live();
		h.socket?.drop();
		const last = h.socket;
		h.voice.stop();
		vi.advanceTimersByTime(60_000);
		expect(h.socket).toBe(last);
		expect(h.voice.status).toBe('off');

		const out = await live();
		out.socket?.onclose?.({ code: 1008 } as CloseEvent);
		expect(out.voice.status).toBe('off');
	});

	it('gives up in the end, and says so', async () => {
		const h = await live();
		h.socket?.drop();
		for (let t = 0; t <= GIVE_UP_MS + 60_000; t += 1000) {
			vi.advanceTimersByTime(1000);
			if (h.socket?.readyState === 0) h.socket.drop();
		}
		expect(h.voice.status).toBe('error');
		expect(h.voice.error).toBe('Voice ended: the connection did not come back');
	});
});

describe('LiveVoice on a connection that stays open and goes silent', () => {
	beforeEach(() => vi.useFakeTimers());
	afterEach(() => vi.useRealTimers());

	it.each([
		['longer than it would try to reconnect: it is over', GIVE_UP_MS + 1000, false, 'error'],
		['less: it goes on', GIVE_UP_MS - 60_000, false, 'listening'],
		['longer, but muted: it goes on', GIVE_UP_MS + 1000, true, 'listening']
	])('a page that slept %s', async (_, ms, muted, status) => {
		const h = await live();
		if (muted) h.voice.setMuted(true);
		// No timer runs in a page that sleeps.
		vi.setSystemTime(Date.now() + ms);
		h.voice.reconnect(true);
		await h.settle();
		expect(h.voice.status).toBe(status);
		expect(h.voice.active && !h.voice.muted).toBe(status === 'listening' && !muted);
	});

	it('a call ended from another device is over, and does not come back', async () => {
		const h = await live();
		const { socket } = h;
		h.socket?.frame({ type: 'moved', device: 'Chrome · Android', ended: true });
		expect(h.voice.active).toBe(false);
		expect(h.left).toHaveBeenCalledWith('Chrome · Android', true);
		vi.advanceTimersByTime(TRANSCRIPT_WAIT_MS + GIVE_UP_MS);
		h.voice.reconnect(true);
		expect(h.voice.active).toBe(false);
		expect(h.socket).toBe(socket);
	});

	const FOUND_MS = 10_500;

	async function live(answers = true, opts: Parameters<typeof harness>[0] = {}) {
		const h = harness({ sentSound: false, ...opts, chunker: { minPartMs: 5000, maxPartMs: 28_000 } });
		await h.voice.start('sess');
		h.socket?.open();
		if (answers) h.socket?.frame({ type: 'resumed', utterances: 0 });
		await h.settle();
		return h;
	}
	type Live = Awaited<ReturnType<typeof live>>;
	const say = (h: Live, ms: number) => {
		h.cb?.onSpeechStart();
		hears(h.cb, ms, 0.2, 0.9);
		h.cb?.onSpeechEnd();
	};
	const audio = (sock: FakeSocket) => kinds(sock.sent).filter((k) => typeof k === 'number');
	/** The next attempt, up to what the server says it had dealt with. */
	const back = (h: Live, utterances: number) => {
		vi.advanceTimersByTime(RETRY_MS[0]);
		const sock = h.socket as FakeSocket;
		sock.open();
		expect(audio(sock)).toEqual([]);
		sock.frame({ type: 'resumed', utterances });
		return sock;
	};

	const states: [string, (h: Live) => void][] = [
		['idle', () => {}],
		['muted', (h) => h.voice.setMuted(true)],
		[
			'while a reply plays',
			(h) => {
				h.socket?.frame({ type: 'state', state: 'speaking' });
				h.player.playing = true;
				h.idle(false);
			}
		],
		['while speaking', (h) => h.cb?.onSpeechStart()]
	];
	for (const [name, enter] of states) {
		it(`reconnects ${name}, by the timer alone`, async () => {
			const h = await live();
			enter(h);
			const old = h.socket as FakeSocket;
			vi.advanceTimersByTime(FOUND_MS);
			expect(h.voice.status).toBe('reconnecting');
			expect(old.closed).toBe(true);
			expect(h.player.stop).not.toHaveBeenCalled();
			back(h, 0);
			expect(h.socket).not.toBe(old);
			expect(['listening', 'speaking']).toContain(h.voice.status);
			expect(h.voice.muted).toBe(name === 'muted');
			expect(h.opened).toHaveLength(1);
		});
	}

	it('finds out from microphone frames alone, as timers barely run with the screen off', async () => {
		const h = await live();
		for (let t = 0; t < FOUND_MS; t += FRAME_MS) {
			vi.setSystemTime(Date.now() + FRAME_MS);
			hears(h.cb, FRAME_MS, 0.001, 0.01);
		}
		expect(h.voice.status).toBe('reconnecting');
	});

	it('asks at once when the network or the page comes back, and waits less', async () => {
		const h = await live();
		h.voice.reconnect(true);
		expect(h.socket?.asked('ping')).toHaveLength(1);
		vi.advanceTimersByTime(4000);
		expect(h.voice.status).toBe('reconnecting');
	});

	it('stays on a connection that answers', async () => {
		const h = await live();
		const sock = h.socket as FakeSocket;
		for (let t = 0, seen = 0; t < 120_000; t += 1000) {
			vi.advanceTimersByTime(1000);
			const pings = sock.asked('ping').length;
			if (pings > seen) sock.frame({ type: 'pong' });
			seen = pings;
		}
		expect(h.socket).toBe(sock);
		expect(h.voice.status).toBe('listening');
		expect(sock.asked('ping').length).toBeGreaterThan(10);
	});

	it('gives a long upload the time it takes', async () => {
		const h = harness({ chunker: { sampleRate: 16_000, minPartMs: 60_000, maxPartMs: 60_000 } });
		await h.voice.start('sess');
		h.socket?.open();
		h.socket?.frame({ type: 'resumed', utterances: 0 });
		await h.settle();
		h.cb?.onSpeechStart();
		hears(h.cb, 28_000, 0.2, 0.9, 16_000);
		h.cb?.onSpeechEnd();
		vi.advanceTimersByTime(15_000);
		expect(h.voice.status).toBe('listening');
		vi.advanceTimersByTime(15_000);
		expect(h.voice.status).toBe('reconnecting');
	});

	it('never declares an older server dead, and repeats to it as before', async () => {
		const h = await live(false);
		vi.advanceTimersByTime(120_000);
		expect(h.voice.status).toBe('listening');
		say(h, 320);
		h.socket?.drop();
		vi.advanceTimersByTime(RETRY_MS[0]);
		h.socket?.open();
		expect(audio(h.socket as FakeSocket)).toEqual([640]);
	});

	it('says again only what the server had not dealt with', async () => {
		const h = await live();
		say(h, 320);
		h.socket?.frame({ type: 'delivered', utterances: 1, sent: true });
		say(h, 640);
		say(h, 960);
		vi.advanceTimersByTime(FOUND_MS);
		say(h, 1280);
		const second = back(h, 2);
		expect(second.asked('resume')).toEqual([
			{ type: 'resume', conversation: h.socket?.asked('resume')[0].conversation, utterances: 1, again: true, plays: true }
		]);
		expect(audio(second)).toEqual([1920, 2560]);
		second.frame({ type: 'delivered', utterances: 1, sent: true });
		vi.advanceTimersByTime(FOUND_MS);
		const third = back(h, 3);
		expect(third.asked('resume')[0].utterances).toBe(3);
		expect(audio(third)).toEqual([2560]);
	});

	it('tells a new connection which lines of the reply it need not read again', async () => {
		const h = await live();
		h.socket?.frame({ type: 'speak_start', line_id: '1-1', text: 'First line.' });
		h.socket?.frame({ type: 'speak_end', line_id: '1-1' });
		h.socket?.frame({ type: 'speak_start', line_id: '1-2', text: 'Cut off.' });
		vi.advanceTimersByTime(FOUND_MS);
		const second = back(h, 0);
		expect(second.asked('resume')[0].heard).toBe('First line.');
		say(h, 320);
		second.frame({ type: 'delivered', utterances: 1, sent: true });
		vi.advanceTimersByTime(FOUND_MS);
		expect(back(h, 1).asked('resume')[0].heard).toBeUndefined();
	});

	it('keeps what is said while the server hands over, and tries again when it never does', async () => {
		const h = await live();
		vi.advanceTimersByTime(FOUND_MS);
		vi.advanceTimersByTime(RETRY_MS[0]);
		const silent = h.socket as FakeSocket;
		silent.open();
		say(h, 320);
		expect(audio(silent)).toEqual([]);
		vi.advanceTimersByTime(12_000);
		expect(h.socket).not.toBe(silent);
		h.socket?.open();
		h.socket?.frame({ type: 'resumed', utterances: 0 });
		expect(audio(h.socket as FakeSocket)).toEqual([640]);
	});

	it('still says the last words when left while the server hands over', async () => {
		const h = await live();
		say(h, 320);
		say(h, 640);
		vi.advanceTimersByTime(FOUND_MS + RETRY_MS[0]);
		const sock = h.socket as FakeSocket;
		sock.open();
		h.voice.finish();
		expect(sock.closed).toBe(false);
		sock.frame({ type: 'resumed', utterances: 1 });
		expect(audio(sock)).toEqual([1280]);
		sock.close();
	});

	it('delivers what was said without a connection after voice has ended', async () => {
		const notSent = vi.fn();
		const h = await live(true, { notSent, sentSound: true });
		say(h, 320);
		h.socket?.drop();
		say(h, 640);
		h.voice.finish();
		expect(h.voice.status).toBe('off');
		vi.advanceTimersByTime(RETRY_MS[0]);
		const dead = h.socket as FakeSocket;
		dead.drop();
		vi.advanceTimersByTime(RETRY_MS[1]);
		const sock = h.socket as FakeSocket;
		expect(sock).not.toBe(dead);
		sock.open();
		sock.frame({ type: 'resumed', utterances: 1 });
		expect(audio(sock)).toEqual([1280]);
		expect(h.opened).toHaveLength(1);
		sock.frame({ type: 'delivered', utterances: 1, sent: true });
		vi.advanceTimersByTime(HAND_OVER_MS);
		expect(sock.closed).toBe(true);
		expect(h.socket).toBe(sock);
		expect(h.tones.play.mock.lastCall?.[0]).toBe('sent');
		expect(notSent).not.toHaveBeenCalled();
	});

	it('calls a message sent once it is confirmed, and hands one back that is lost', async () => {
		const undelivered = vi.fn();
		const h = await live(true, { undelivered, sentSound: true });
		const tones = () => h.tones.play.mock.calls.map(([t]) => t);
		say(h, 320);
		const sock = h.socket as FakeSocket;
		sock.frame({ type: 'delivered', utterances: 1, sent: true, quiet: true });
		expect(tones()).toEqual([]);
		sock.frame({ type: 'delivered', utterances: 1, sent: true });
		expect(tones()).toEqual(['sent']);
		sock.frame({ type: 'undelivered', session_id: 'b', text: 'Is it done?' });
		expect(tones()).toEqual(['sent', 'unsent']);
		expect(undelivered).toHaveBeenCalledExactlyOnceWith('b', 'Is it done?');
	});

	it('says that it was not sent when no connection comes back after the end', async () => {
		const notSent = vi.fn();
		const h = await live(true, { notSent, sentSound: true });
		h.socket?.drop();
		say(h, 640);
		h.voice.finish();
		for (let ms = 0; ms < HAND_OVER_MS + 20_000; ms += 1000) {
			vi.advanceTimersByTime(1000);
			if (h.socket?.readyState === 0) h.socket.drop();
		}
		expect(h.tones.play.mock.calls.map(([t]) => t)).toEqual(['unsent']);
		expect(notSent).toHaveBeenCalledOnce();
	});

	it('keeps the last words while nobody is signed in, and drops them for another person', async () => {
		for (const back of [true, false]) {
			let signedIn = true;
			const h = await live(true, { signedIn: () => signedIn });
			say(h, 640);
			const old = h.socket as FakeSocket;
			signedIn = false;
			old.drop();
			h.voice.finish();
			const last = h.socket;
			vi.advanceTimersByTime(2 * HAND_OVER_MS);
			expect(h.socket, 'no connection meanwhile').toBe(last);
			if (!back) h.voice.forget();
			signedIn = true;
			vi.advanceTimersByTime(10_000);
			expect(h.socket !== last).toBe(back);
		}
	});

	it('takes the last words over from a connection that only looks open', async () => {
		const h = await live();
		say(h, 640);
		const dead = h.socket as FakeSocket;
		h.voice.finish();
		vi.advanceTimersByTime(TRANSCRIPT_WAIT_MS + RETRY_MS[0]);
		expect(dead.closed).toBe(true);
		const sock = h.socket as FakeSocket;
		expect(sock).not.toBe(dead);
		sock.open();
		sock.frame({ type: 'resumed', utterances: 0 });
		expect(audio(sock)).toEqual([1280]);
	});

	const ask = { type: 'ask', text: 'Home stop', sessions: ['b', 'a'] };
	const asked = async (opts: Parameters<typeof harness>[0] = {}) => {
		const notSent = vi.fn();
		const talk = vi.fn();
		const h = await live(true, { notSent, talk, sentSound: true, multi: true, ...opts });
		say(h, 320);
		h.socket?.frame({ type: 'transcript', text: 'Home stop' });
		h.socket?.frame(ask);
		h.socket?.frame({ type: 'delivered', utterances: 1, sent: false });
		h.tones.play.mockClear();
		return { h, notSent, talk };
	};
	const said = { type: 'utterance_end' };

	it('says that the words of an open question are lost with the connection, and sends no answer to it', async () => {
		const { h, notSent, talk } = await asked();
		h.socket?.drop();
		say(h, 640);
		const sock = back(h, 1);
		expect(audio(sock)).toEqual([]);
		expect(sock.texts()).toContainEqual(said);
		expect(notSent).toHaveBeenCalledOnce();
		expect(talk).toHaveBeenCalledWith({ type: 'closed' });
		expect(h.tones.play.mock.calls.map(([t]) => t)).toEqual(['unsent']);
		sock.frame({ type: 'delivered', utterances: 1, sent: false });
		say(h, 960);
		expect(audio(sock)).toEqual([1920]);
	});

	it('knows of an answer that got through before the connection was lost', async () => {
		const { h, notSent } = await asked();
		say(h, 640);
		h.socket?.frame({ type: 'transcript', text: 'Yes.' });
		h.socket?.drop();
		expect(audio(back(h, 2))).toEqual([]);
		expect(notSent).not.toHaveBeenCalled();
	});

	it('says that the words of an open question were not sent when voice ends', async () => {
		for (const end of ['stop', 'finish'] as const) {
			const { h, notSent } = await asked();
			vi.advanceTimersByTime(TRANSCRIPT_WAIT_MS);
			h.voice[end]();
			vi.advanceTimersByTime(HAND_OVER_MS);
			expect(notSent, end).toHaveBeenCalledOnce();
		}
		const { h, notSent } = await asked();
		say(h, 640);
		h.voice.finish();
		h.socket?.frame({ type: 'delivered', utterances: 2, sent: true });
		vi.advanceTimersByTime(HAND_OVER_MS);
		expect(notSent, 'the last word was the answer').not.toHaveBeenCalled();
	});

	it('forgets the question once the talk is elsewhere', async () => {
		const { h, notSent, talk } = await asked();
		h.socket?.frame({ type: 'session', session_id: 'b', name: 'Home', follows: false });
		expect(talk).toHaveBeenCalledWith({ type: 'closed' });
		h.voice.stop();
		expect(notSent).not.toHaveBeenCalled();
	});

	it('plays no sound for a command, which sends nothing', async () => {
		const h = await live(true, { sentSound: true });
		say(h, 320);
		h.socket?.frame({ type: 'delivered', utterances: 1, sent: true, quiet: true });
		expect(h.tones.play).not.toHaveBeenCalled();
		say(h, 320);
		h.socket?.frame({ type: 'delivered', utterances: 2, sent: true });
		expect(h.tones.play.mock.lastCall?.[0]).toBe('sent');
	});

	it('tells the server that voice ended without a connection, as soon as there is one', async () => {
		for (const end of ['stop', 'finish'] as const) {
			const h = await live();
			const conversation = h.socket?.asked('resume')[0].conversation;
			h.socket?.drop();
			h.voice[end]();
			for (let ms = 0; ms < HAND_OVER_MS * 2; ms += 1000) {
				vi.advanceTimersByTime(1000);
				if (h.socket?.readyState === 0) h.socket.drop();
			}
			vi.advanceTimersByTime(RETRY_MS.at(-1) ?? 0);
			const sock = h.socket as FakeSocket;
			expect(sock.asked('end')).toEqual([]);
			sock.open();
			expect(sock.asked('resume')).toMatchObject([{ conversation, silent: true }]);
			expect(sock.asked('end')).toHaveLength(1);
			expect([sock.closed, h.opened.length]).toEqual([true, 1]);
			vi.advanceTimersByTime(HAND_OVER_MS);
			expect(h.socket, 'once').toBe(sock);
		}
	});

	it('tells the server also when a new call came to nothing before there was a connection', async () => {
		const h = await live();
		const conversation = h.socket?.asked('resume')[0].conversation;
		h.socket?.drop();
		h.voice.stop();
		h.socket?.drop();
		await h.voice.start('sess');
		vi.advanceTimersByTime(HAND_OVER_MS);
		h.voice.stop();
		vi.advanceTimersByTime((RETRY_MS.at(-1) ?? 0) + 1000);
		const sock = h.socket as FakeSocket;
		sock.open();
		expect(sock.asked('resume')).toMatchObject([{ conversation, silent: true }]);
		expect(sock.asked('end')).toHaveLength(1);
	});

	it('leaves it at that when a new call has begun, or the server was told', async () => {
		const h = await live();
		h.voice.stop();
		const told = h.socket;
		vi.advanceTimersByTime(HAND_OVER_MS);
		expect([h.socket, told?.asked('end').length]).toEqual([told, 1]);
		await h.voice.start('sess');
		h.socket?.open();
		h.socket?.frame({ type: 'resumed', utterances: 0 });
		h.socket?.drop();
		h.voice.stop();
		h.socket?.drop();
		await h.voice.start('sess');
		const now = h.socket;
		now?.open();
		now?.frame({ type: 'resumed', utterances: 0 });
		vi.advanceTimersByTime(RETRY_MS[0]);
		expect(h.socket).toBe(now);
	});

	it('names a new conversation each time voice starts', async () => {
		const h = await live();
		const first = h.socket?.asked('resume')[0].conversation;
		h.voice.stop();
		await h.voice.start('sess');
		h.socket?.open();
		expect(first).toBeTruthy();
		expect(h.socket?.asked('resume')[0].conversation).not.toBe(first);
	});
});

describe('LiveVoice says by sound what became of a message', () => {
	async function live(opts: Parameters<typeof harness>[0] = {}) {
		const h = harness(opts);
		await h.voice.start('sess');
		h.socket?.open();
		await h.settle();
		return h;
	}
	type Live = Awaited<ReturnType<typeof live>>;
	const played = (h: Live) => h.tones.play.mock.calls.map(([tone]) => tone);
	const delivered = (h: Live, utterances: number, sent = true) =>
		h.socket?.frame({ type: 'delivered', utterances, sent });

	it('once per message, when it is delivered and not when speech ends', async () => {
		const h = await live();
		expect(h.tones.unlock).toHaveBeenCalledTimes(1);
		speak(h, [0.1, 0.1]);
		speak(h, [0.1, 0.1]);
		h.socket?.frame({ type: 'transcript', text: 'two parts' });
		expect(played(h)).toEqual([]);
		delivered(h, 2);
		expect(played(h)).toEqual(['sent']);
	});

	it('another one when nothing was understood or the sending failed, once', async () => {
		const h = await live();
		speak(h, [0.1, 0.1]);
		delivered(h, 1, false);
		expect(played(h)).toEqual(['unsent']);
		vi.setSystemTime(Date.now() + TONE_MS);
		speak(h, [0.1, 0.1]);
		h.socket?.frame({ type: 'error', message: 'transcription failed' });
		delivered(h, 2, false);
		expect(played(h)).toEqual(['unsent', 'unsent']);
		speak(h, [0.1, 0.1]);
		delivered(h, 3);
		expect(played(h).at(-1)).toBe('sent');
	});

	it('not for an error about something else, as a reply that cannot be spoken', async () => {
		const h = await live();
		h.socket?.frame({ type: 'error', message: 'speech service unreachable' });
		expect(played(h)).toEqual([]);
	});

	it('never over a reply: a failure waits for its end, a success is dropped', async () => {
		const h = await live();
		speak(h, [0.1, 0.1]);
		speak(h, [0.1, 0.1]);
		h.player.playing = true;
		h.idle(false);
		delivered(h, 1);
		h.player.playing = false;
		h.idle(true);
		expect(played(h)).toEqual([]);
		h.player.playing = true;
		h.idle(false);
		delivered(h, 2, false);
		expect(played(h)).toEqual([]);
		h.player.playing = false;
		h.idle(true);
		expect(played(h)).toEqual(['unsent']);
		h.idle(true);
		expect(played(h)).toEqual(['unsent']);

		h.player.playing = true;
		h.idle(false);
		delivered(h, 3, false);
		delivered(h, 4);
		h.player.playing = false;
		h.idle(true);
		expect(played(h)).toEqual(['unsent', 'unsent']);
	});

	it('also for the last words said before leaving voice', async () => {
		const h = await live();
		speak(h, [0.1, 0.1]);
		h.voice.finish();
		delivered(h, 1);
		expect(played(h)).toEqual(['sent']);
		h.socket?.close();
	});

	it('for what a new connection finds had been sent on the dead one', async () => {
		const h = await live();
		h.socket?.frame({ type: 'resumed', utterances: 0 });
		speak(h, [0.1, 0.1]);
		h.socket?.drop();
		h.voice.reconnect(true);
		h.socket?.open();
		h.socket?.frame({ type: 'resumed', utterances: 1 });
		expect(played(h)).toEqual(['sent']);
		h.voice.stop();
	});

	describe('heard by the microphone, which takes it for speech', () => {
		beforeEach(() => vi.useFakeTimers());
		afterEach(() => vi.useRealTimers());

		const SECOND = 16_000;
		const hum = (level: number, n = SECOND) =>
			new Float32Array(n).map((_, i) => level * Math.sin(i * i * 1e-5 + i * 0.07));
		const quiet = new Float32Array(SECOND);
		const ring = (...tones: [VoiceTone, number][]) => {
			const s = new Float32Array(2 * SECOND);
			for (const [tone, ms] of tones) {
				renderTone(TONES[tone], SECOND).forEach((v, i) => {
					s[(ms * SECOND) / 1000 + i] += v;
				});
			}
			return s;
		};

		async function listening(whisper: boolean, fan = 0.002) {
			const chunker = { sampleRate: SECOND, minPartMs: 5000, maxPartMs: 28_000, preRollMs: 200 };
			const h = await live({ whisper, chunker });
			let seed = 1;
			const noise = () => {
				seed = (seed * 16_807) % 2_147_483_647;
				return (seed / 2_147_483_647 - 0.5) * 3.46 * fan;
			};
			const hear = (sounds: Float32Array[], ms: number) => {
				for (let at = 0; at + 512 <= (ms * SECOND) / 1000; at += 512) {
					vi.advanceTimersByTime(FRAME_MS);
					const f = new Float32Array(512).map((_, i) => sounds.reduce((v, s) => v + (s[at + i] ?? 0), noise()));
					h.cb?.onFrame(f, 0.9);
				}
			};
			hear([], 1500);
			return {
				h,
				hear,
				announced: () => h.socket?.log.filter((m) => typeof m === 'string' && aboutSpeech(m)).length,
				bytes: () =>
					kinds(h.socket?.sent ?? []).reduce<number>((n, k) => (typeof k === 'number' ? n + k : n), 0)
			};
		}

		for (const whisper of [true, false]) {
			const mode = whisper ? 'whisper' : 'voice';
			it(`${mode}: alone, it is neither announced nor sent`, async () => {
				const { h, hear, announced, bytes } = await listening(whisper);
				for (const end of ['onMisfire', 'onSpeechEnd'] as const) {
					delivered(h, 1);
					h.cb?.onSpeechStart();
					hear([ring(['sent', 0])], 1000);
					h.cb?.[end]();
					hear([], 1500);
				}
				delivered(h, 1);
				h.cb?.onSpeechStart();
				const both = ring(['sent', 0], ['unsent', 320]);
				hear([both], 320);
				delivered(h, 2, false);
				hear([both.subarray((320 * SECOND) / 1000)], 1000);
				h.cb?.onSpeechEnd();
				expect([announced(), bytes()]).toEqual([0, 0]);
				h.voice.stop();
			});

			it(`${mode}: what is said over it is sent whole, though no louder than a fan`, async () => {
				for (const [fan, level, ms] of [[0.002, 0.05, 450], [0.01, 0.015, 900], [0.01, 0.0105, 2000]]) {
					const { h, hear, announced, bytes } = await listening(whisper, fan);
					delivered(h, 1);
					h.cb?.onSpeechStart();
					hear([ring(['sent', 0]), hum(level, 3 * SECOND)], ms);
					h.cb?.onSpeechEnd();
					for (let i = 0; i < 3; i++) hear([quiet], 1000);
					h.voice.sendNow();
					expect(announced()).toBe(1);
					expect(bytes()).toBeGreaterThanOrEqual((ms - FRAME_MS) * 32);
					h.voice.stop();
				}
			});

			it(`${mode}: a reply right after it is not taken for an answer`, async () => {
				const { h, hear, announced, bytes } = await listening(whisper);
				delivered(h, 1);
				h.cb?.onSpeechStart();
				hear([ring(['sent', 0])], 300);
				h.player.playing = true;
				h.idle(false);
				hear([hum(0.05)], 1000);
				h.cb?.onSpeechEnd();
				hear([hum(0.05)], 1000);
				expect([announced(), bytes()]).toEqual([0, 0]);
				h.voice.stop();
			});
		}
	});

	it('still tells of a failure after a false start over a sound', async () => {
		const h = await live({ whisper: true });
		delivered(h, 1);
		h.cb?.onSpeechStart();
		h.cb?.onMisfire();
		delivered(h, 2, false);
		expect(played(h)).toEqual(['sent', 'unsent']);
	});

	it('for each message that fails, not only the first', async () => {
		const h = await live();
		vi.useFakeTimers();
		for (let n = 1; n <= 3; n++) {
			vi.advanceTimersByTime(TONE_MS);
			speak(h, [0.1, 0.1]);
			h.socket?.frame({ type: 'error', message: 'send failed' });
			h.socket?.frame({ type: 'error', message: 'send failed' });
			expect(played(h)).toHaveLength(n);
		}
		vi.useRealTimers();
	});

	it('softer in whisper mode, and not at all when switched off or in a voice note', async () => {
		const h = await live({ whisper: true });
		speak(h, [0.1, 0.1]);
		delivered(h, 1);
		expect(h.tones.play).toHaveBeenLastCalledWith('sent', true, 1);
		for (const opts of [{ sentSound: false }, { playingElsewhere: () => true }]) {
			const off = await live(opts);
			delivered(off, 1);
			delivered(off, 2, false);
			expect(played(off)).toEqual([]);
		}
	});
});

describe('LiveVoice with several sessions', () => {
	it('names only the session it starts in unless several are asked for', async () => {
		const one = harness();
		await one.voice.start('a');
		expect(one.socket?.url).not.toContain('multi');
		const many = harness({ multi: true });
		await many.voice.start('a');
		expect(many.socket?.url).toContain('session=a&multi=true');
		one.voice.stop();
		many.voice.stop();
	});

	it('lets a reply finish when a follow-up takes the place of its session', async () => {
		vi.useFakeTimers();
		const moved = vi.fn();
		const h = harness({ moved });
		await h.voice.start('a');
		h.socket?.open();
		await h.settle();
		h.socket?.frame({ type: 'speak_start', line_id: '1-1', text: 'Long story.' });
		h.player.stop.mockClear();
		h.player.end.mockClear();
		h.socket?.frame({ type: 'session', session_id: 'a2', name: 'A 2', follows: true });
		expect(moved).toHaveBeenCalledWith('a2', 'A 2');
		expect(h.player.stop).not.toHaveBeenCalled();
		h.socket?.frame({ type: 'speak_end', line_id: '1-1' });
		expect(h.player.end).toHaveBeenCalledWith('1-1');
		expect(h.release).not.toHaveBeenCalled();
		h.socket?.onclose?.({ code: 1006 } as CloseEvent);
		vi.advanceTimersByTime(500);
		expect(h.socket?.url).toContain('session=a2');
		h.voice.stop();
		vi.useRealTimers();
	});

	it('tells the server whom the user can call, and again when that changes', async () => {
		const h = harness({ multi: true });
		await h.voice.start('a');
		h.socket?.open();
		await h.settle();
		const roster = { type: 'roster', sessions: [{ id: 'a', name: 'Work' }, { id: 'b', name: 'Home', voice: 'juno' }] };
		expect(h.socket?.asked('roster')).toEqual([roster]);
		h.voice.syncSessions();
		expect(h.socket?.asked('roster')).toEqual([roster, roster]);
		h.voice.stop();
	});

	it('tells the server which sentences were heard, not which were made', async () => {
		vi.useFakeTimers();
		const h = harness({ multi: true });
		h.player.stop.mockImplementation(() => h.idle(true));
		await h.voice.start('a');
		h.socket?.open();
		await h.settle();
		const comes = (id: string) => {
			h.socket?.frame({ type: 'speak_start', line_id: id, text: 'Shall I?' });
			h.socket?.frame({ type: 'speak_end', line_id: id });
		};
		const played = () => h.socket?.asked('played').map((m) => (m as { line_id?: string }).line_id);
		comes('1-1');
		comes('1-2');
		h.line('1-1');
		expect(played()).toEqual([]);
		h.line('1-2');
		expect(played()).toEqual(['1-1']);
		h.idle(true);
		expect(played()).toEqual(['1-1', '1-2']);
		comes('1-3');
		h.line('1-3');
		vi.advanceTimersByTime(CUT_HEARD_MS - 1);
		h.voice.interrupt();
		expect(played(), 'cut before it was understood').toEqual(['1-1', '1-2']);
		comes('2-1');
		h.line('2-1');
		vi.advanceTimersByTime(CUT_HEARD_MS);
		h.voice.interrupt();
		expect(played()).toEqual(['1-1', '1-2', '2-1']);
		const long = 'All tests pass and the branch is clean, shall I push it?';
		h.socket?.frame({ type: 'speak_start', line_id: '3-1', text: long });
		h.line('3-1');
		vi.advanceTimersByTime(CUT_HEARD_MS);
		h.voice.interrupt();
		expect(played(), 'its question had not come yet').toEqual(['1-1', '1-2', '2-1']);
		h.socket?.frame({ type: 'speak_start', line_id: '4-1', text: long });
		h.line('4-1');
		vi.advanceTimersByTime(long.length * CUT_HEARD_MS_PER_CHAR);
		h.voice.interrupt();
		expect(played()).toEqual(['1-1', '1-2', '2-1', '4-1']);
		h.speed = 2;
		h.socket?.frame({ type: 'speak_start', line_id: '5-1', text: long });
		h.line('5-1');
		vi.advanceTimersByTime((long.length * CUT_HEARD_MS_PER_CHAR) / 2);
		h.voice.interrupt();
		expect(played()?.at(-1), 'said twice as fast').toBe('5-1');
		const types = h.socket?.log.filter((s) => typeof s === 'string').map((s) => JSON.parse(s as string).type);
		expect(types?.slice(-2), 'before what makes the server drop the line').toEqual(['played', 'interrupt']);
		h.voice.stop();
		vi.useRealTimers();
	});

	it('shows each sentence beside the one who says it, when it sounds', async () => {
		const talk = vi.fn();
		const h = harness({ multi: true, talk });
		await h.voice.start('a');
		h.socket?.open();
		await h.settle();
		h.socket?.frame({ type: 'speak_start', line_id: '1-1', text: 'Done.', session_id: 'b' });
		expect(talk).not.toHaveBeenCalledWith(expect.objectContaining({ type: 'speaks' }));
		h.line('1-1');
		expect(talk).toHaveBeenLastCalledWith({ type: 'speaks', session: 'b', text: 'Done.' });
		h.socket?.frame({ type: 'hold', session_id: 'b', text: 'is it done?', ms: 1000 });
		expect(talk).toHaveBeenLastCalledWith({ type: 'hold', session: 'b', text: 'is it done?', ms: 1000 });
		h.voice.cancelHold();
		h.voice.answer('b');
		expect(h.socket?.asked('cancel')).toEqual([{ type: 'cancel' }]);
		expect(h.socket?.asked('answer')).toEqual([{ type: 'answer', session_id: 'b' }]);
		h.voice.stop();
	});

	it('asks for a session picked by hand only when there may be several', async () => {
		for (const multi of [true, false]) {
			const h = harness({ multi });
			await h.voice.start('a');
			h.socket?.open();
			await h.settle();
			h.voice.focus('a');
			h.voice.focus('b');
			expect(h.socket?.asked('focus')).toEqual(multi ? [{ type: 'focus', session_id: 'b' }] : []);
			h.voice.stop();
		}
	});

	it('picks the session tapped while there was no connection, after what was said before the tap', async () => {
		vi.useFakeTimers();
		const h = harness({ multi: true });
		await h.voice.start('a');
		h.socket?.open();
		await h.settle();
		h.socket?.drop();
		const say = (ms: number) => {
			h.cb?.onSpeechStart();
			hears(h.cb, ms, 0.2, 0.9);
			h.cb?.onSpeechEnd();
		};
		say(320);
		h.voice.focus('b');
		say(640);
		vi.advanceTimersByTime(RETRY_MS[0]);
		h.socket?.open();
		const order = (h.socket?.log ?? []).map((d) => (typeof d === 'string' ? JSON.parse(d).type : d.byteLength));
		const said = order.filter((o) => o === 'focus' || typeof o === 'number');
		expect(said.slice(0, 2)).toEqual([640, 'focus']);
		expect(said.slice(2).reduce((sum, bytes) => sum + bytes, 0)).toBe(1280);
		h.voice.stop();
		vi.useRealTimers();
	});

	it('goes on with the session the server moved to, there after a reconnect too', async () => {
		vi.useFakeTimers();
		const moved = vi.fn();
		const h = harness({ multi: true, moved });
		await h.voice.start('a');
		h.socket?.open();
		await h.settle();
		h.socket?.frame({ type: 'speak_start', line_id: '1-1', text: 'Long story.' });
		h.player.stop.mockClear();
		h.socket?.frame({ type: 'session', session_id: 'b', name: 'Backlog' });
		expect(moved).toHaveBeenCalledWith('b', 'Backlog');
		expect(h.player.stop).toHaveBeenCalledOnce();
		h.player.begin.mockClear();
		h.socket?.frame({ type: 'speak_start', line_id: '1-2', text: 'Stale.' });
		expect(h.player.begin).not.toHaveBeenCalled();
		h.socket?.frame({ type: 'speak_start', line_id: '2-1', text: 'Backlog.' });
		expect(h.player.begin).toHaveBeenCalledWith('2-1');
		const first = h.socket;
		first?.onclose?.({ code: 1006 } as CloseEvent);
		vi.advanceTimersByTime(500);
		expect(h.socket).not.toBe(first);
		expect(h.socket?.url).toContain('session=b&multi=true');
		h.voice.stop();
		vi.useRealTimers();
	});
});

describe('a voice of its own for a session', () => {
	const modes = (h: ReturnType<typeof harness>) => h.socket?.asked('mode');

	it('is asked for at the start and changes during live voice, for the next sentence', async () => {
		let own: string | undefined = 'juno';
		const h = harness({ voiceOf: () => own });
		void h.voice.start('a');
		h.socket?.open();
		await h.settle();
		expect(modes(h)).toMatchObject([{ voice: 'juno' }]);
		h.voice.syncVoice();
		expect(modes(h), 'nothing changed').toHaveLength(1);
		own = 'harper';
		h.voice.syncVoice();
		expect(modes(h)?.[1]).toEqual({ type: 'mode', voice: 'harper' });
		own = undefined;
		h.voice.syncVoice();
		expect(modes(h)?.[2], "back on the user's").toEqual({ type: 'mode', voice: 'af_sky' });
	});

	it('goes with its place in the roster when there are several', async () => {
		let own: string | undefined;
		const h = harness({ multi: true, voiceOf: (id) => (id === 'a' ? own : undefined) });
		void h.voice.start('a');
		h.socket?.open();
		await h.settle();
		own = 'harper';
		h.voice.syncVoice();
		h.voice.syncVoice();
		const rosters = h.socket?.asked('roster') as unknown as { sessions: { id: string; voice?: string }[] }[];
		expect(rosters.map((r) => r.sessions.map((s) => s.voice))).toEqual([
			[undefined, 'juno'],
			['harper', 'juno']
		]);
		expect(modes(h)).toMatchObject([{ voice: 'af_sky' }]);
	});

	it('is known of each line that sounds', async () => {
		const h = harness({ multi: true });
		void h.voice.start('a');
		h.socket?.open();
		await h.settle();
		h.socket?.frame({ type: 'speak_start', line_id: '1-1', text: 'Hi.', session_id: 'b', voice: 'juno' });
		h.line('1-1');
		expect(h.voice.sounding).toEqual({ session: 'b', text: 'Hi.', voice: 'juno' });
	});
});

describe('a microphone to be opened with other settings', () => {
	async function listening() {
		const h = harness();
		void h.voice.start('a');
		h.socket?.open();
		await h.settle();
		expect(h.opened).toHaveLength(1);
		return h;
	}

	it('closes and opens again at once while nobody speaks, sending what was being said', async () => {
		const h = await listening();
		h.cb?.onSpeechStart();
		h.cb?.onFrame(new Float32Array(20).fill(0.3), 0.9);
		h.voice.micChanged();
		await h.settle();
		expect(h.vad.destroy).toHaveBeenCalledOnce();
		expect(h.opened).toHaveLength(2);
		expect(h.socket?.asked('send_now')).toHaveLength(1);
	});

	it('waits for the end of a reply', async () => {
		const h = await listening();
		h.player.playing = true;
		h.idle(false);
		h.voice.micChanged();
		await h.settle();
		expect(h.vad.destroy).not.toHaveBeenCalled();
		h.player.playing = false;
		h.idle(true);
		await h.settle();
		expect(h.opened).toHaveLength(2);
	});

	it('stays closed while muted and opens anew on unmute', async () => {
		const h = await listening();
		h.voice.setMuted(true);
		h.voice.micChanged();
		await h.settle();
		expect(h.opened).toHaveLength(1);
		h.voice.setMuted(false);
		await h.settle();
		expect(h.opened).toHaveLength(2);
	});

	it('opens only once the old one is closed', async () => {
		const h = await listening();
		let closed = () => {};
		h.vad.destroy.mockReturnValue(new Promise<void>((r) => (closed = r)));
		h.voice.micChanged();
		await h.settle();
		expect(h.opened).toHaveLength(1);
		closed();
		await h.settle();
		await h.settle();
		expect(h.opened).toHaveLength(2);
	});
});

describe('files that go with what is said', () => {
	const asked = (h: ReturnType<typeof harness>) => h.socket?.asked('attach') as unknown as { id: string; files: string[] | null }[];

	it('are named again on a new connection until they have gone', async () => {
		vi.useFakeTimers();
		const attached = vi.fn();
		const h = harness({ attached });
		void h.voice.start('s1');
		h.voice.attach('s1', '1', ['/up/shot.png']);
		h.socket?.open();
		await h.settle();
		expect(asked(h)).toEqual([{ type: 'attach', id: '1', session_id: 's1', files: ['/up/shot.png'] }]);
		h.socket?.drop();
		await vi.advanceTimersByTimeAsync(RETRY_MS[0] + 1000);
		h.socket?.open();
		expect(asked(h), 'the first one is gone with its connection').toHaveLength(1);
		h.socket?.frame({ type: 'attached', id: '1' });
		expect(attached).toHaveBeenCalledWith('1');
		h.socket?.drop();
		await vi.advanceTimersByTimeAsync(RETRY_MS[1] + 1000);
		h.socket?.open();
		expect(asked(h)).toEqual([]);
		h.voice.stop();
		vi.useRealTimers();
	});

	it('follow a session to the one that continues it', async () => {
		const h = harness();
		void h.voice.start('s1');
		h.socket?.open();
		await h.settle();
		h.voice.attach('s1', '1', null);
		h.socket?.frame({ type: 'superseded', from: 's1', to: 's2' });
		expect(asked(h).at(-1)).toMatchObject({ id: '1', session_id: 's2', files: null });
		h.voice.stop();
	});
});
