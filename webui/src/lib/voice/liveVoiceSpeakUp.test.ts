import { flushSync } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_VOICE } from '#lib/settings.svelte.ts';
import { LiveVoice, type SocketLike } from './liveVoice.svelte';
import { type AudioLike, SpeechPlayer } from './player';
import { CUE_MS, QUIET_MS } from './speakUp';
import type { VadCallbacks } from './vad';

vi.mock('#lib/config', () => ({ wsBase: () => 'ws://x/api/v1' }));

const FRAME = new Float32Array(32).fill(0.01);
const CALLS = [
	{ id: 'w', name: 'Work', color: 0 },
	{ id: 'h', name: 'Home', color: 1, voice: 'juno' }
];
type Frame = { type: string } & Record<string, unknown>;

/** A call with Work, Home listening in, over a real player. */
async function call() {
	const sent: Frame[] = [];
	const sockets: SocketLike[] = [];
	const mics: unknown[] = [];
	const audios: (AudioLike & { blob: string })[] = [];
	const tones = { unlock: vi.fn(), play: vi.fn(), release: vi.fn() };
	const unheard = vi.fn();
	const left = vi.fn();
	const world = { quietHours: false, sessions: CALLS, own: {} as Record<string, string> };
	let cb = null as VadCallbacks | null;
	const player = new SpeechPlayer({
		mime: () => 'audio/ogg',
		envelope: async () => null,
		createAudio: () => {
			const a: (typeof audios)[number] = {
				src: '',
				blob: '',
				playbackRate: 1,
				onended: null,
				onerror: null,
				play: async () => void audios.push(a),
				pause: () => {}
			};
			return a;
		},
		createUrl: () => 'blob:x',
		revokeUrl: () => {}
	});
	const queued: string[][] = [];
	const voice = new LiveVoice({
		connect: () => {
			const s: SocketLike = {
				binaryType: 'blob',
				readyState: 0,
				onopen: null,
				onclose: null,
				onerror: null,
				onmessage: null,
				send: (d) => void (typeof d === 'string' && sent.push(JSON.parse(d))),
				close: () => {}
			};
			sockets.push(s);
			return s;
		},
		vad: async (c) => {
			cb = c;
			mics.push(c);
			return { start: vi.fn(), pause: vi.fn(), destroy: vi.fn() };
		},
		player,
		tones,
		unheard,
		left,
		device: () => 'Firefox',
		quietHours: () => world.quietHours,
		voiceOf: (id) => world.own[id],
		talk: (e) => void (e.type === 'queued' && queued.push(e.sessions)),
		wakeLock: async () => () => {},
		prefs: () => ({ ...DEFAULT_VOICE, sessions: world.sessions }),
		chunker: { sampleRate: 1000, minPartMs: 100, pauseMs: 20, maxPartMs: 300, preRollMs: 50 }
	});
	const tick = (ms: number) => vi.advanceTimersByTimeAsync(ms);
	await voice.start('w');
	const [sock] = sockets;
	sock.readyState = 1;
	sock.onopen?.(new Event('open'));
	await tick(0);
	const hear = (msg: object | ArrayBuffer) =>
		sock.onmessage?.({ data: msg instanceof ArrayBuffer ? msg : JSON.stringify(msg) } as MessageEvent);
	hear({ type: 'state', state: 'listening' });
	const asked = (type: string) => sent.filter((f) => f.type === type);
	return {
		voice,
		sent,
		sockets,
		mics,
		tones,
		unheard,
		left,
		world,
		tick,
		hear,
		asked,
		queued: () => queued.at(-1) ?? [],
		cb: () => cb as VadCallbacks,
		queue: (session_id: string, text: string, more = {}) =>
			hear({ type: 'queued', id: text, session_id, text, urgent: false, replaces: false, ...more }),
		/** The server says what it was asked to, or a line of a reply. */
		line: (line_id: string, session_id: string, up?: number) => {
			hear({ type: 'speak_start', line_id, session_id, text: line_id, ...(up !== undefined && { up }) });
			hear(new Uint8Array(8).buffer);
			hear({ type: 'speak_end', line_id });
		},
		/** What sounds ends. */
		ended: () => audios.at(-1)?.onended?.(new Event('ended')),
		playing: () => player.playing,
		/** Speech by the user, long and loud enough. */
		talk: (ms = 400) => {
			cb?.onSpeechStart();
			for (let i = 0; i < ms / 32; i++) cb?.onFrame(new Float32Array(32).fill(0.5), 0.95);
		}
	};
}

const lines = (f: Frame | undefined) => (f as unknown as { lines: string[] })?.lines;

describe('another session speaks up', () => {
	beforeEach(() => void vi.useFakeTimers());
	afterEach(() => void vi.useRealTimers());

	it('after a silence, with a sound first, and the talk stays where it is', async () => {
		const h = await call();
		h.queue('h', 'The backup failed. May I retry?');
		expect(h.queued()).toEqual(['h']);
		await h.tick(QUIET_MS - 100);
		expect(h.tones.play).not.toHaveBeenCalled();
		await h.tick(1100);
		expect(h.tones.play).toHaveBeenCalledExactlyOnceWith('aside', false, expect.any(Number));
		await h.tick(CUE_MS);
		expect(h.asked('speak_up')).toEqual([
			{ type: 'speak_up', session_id: 'h', lines: ['The backup failed.', 'May I retry?'] }
		]);
		expect(h.queued()).toEqual([]);
		h.line('1-1', 'h', 0);
		h.line('1-2', 'h', 1);
		h.line('1-3', 'h', 2);
		expect(h.voice.sounding?.session).toBe('h');
		for (let i = 0; i < 3; i++) h.ended();
		expect(h.asked('focus')).toEqual([]);
		h.voice.stop();
		expect(h.unheard).not.toHaveBeenCalled();
	});

	it('not over the user, a reply, work on one, the mute or the quiet hours', async () => {
		const h = await call();
		h.queue('h', 'Done.');
		const silent = async (why: string) => {
			await h.tick(2 * QUIET_MS);
			expect(h.tones.play, why).not.toHaveBeenCalledWith('aside', false, expect.any(Number));
		};
		h.hear({ type: 'state', state: 'thinking' });
		await silent('an answer is on its way');
		h.hear({ type: 'state', state: 'listening' });
		h.line('1-1', 'w');
		await silent('a reply sounds');
		h.ended();
		h.voice.setMuted(true);
		await silent('muted');
		h.voice.setMuted(false);
		await h.tick(0);
		h.world.quietHours = true;
		await silent('quiet hours');
		h.world.quietHours = false;
		h.hear({ type: 'ask', text: 'Home what', sessions: ['h', 'w'] });
		await silent('a question is open');
		h.voice.answer('w');
		h.voice.setOthersSpeak(false);
		await silent('switched off');
		h.voice.setOthersSpeak(true);
		h.cb().onSpeechStart();
		await silent('the user talks');
		h.cb().onSpeechEnd();
		expect(h.queued(), 'it all the while waits').toEqual(['h']);
		h.hear({ type: 'delivered', utterances: 1, sent: false });
		await h.tick(QUIET_MS + 2500);
		expect(h.tones.play).toHaveBeenCalledWith('aside', false, expect.any(Number));
	});

	it('stops when the user starts, without barge-in too, and keeps the rest', async () => {
		const h = await call();
		h.queue('h', 'One. Two.');
		await h.tick(QUIET_MS + 1000 + CUE_MS);
		h.line('1-1', 'h', 0);
		h.line('1-2', 'h', 1);
		h.line('1-3', 'h', 2);
		h.ended();
		h.ended();
		expect(h.playing()).toBe(true);
		for (let i = 0; i < 40; i++) h.cb().onFrame(FRAME, 0.1);
		h.talk();
		expect(h.playing()).toBe(false);
		expect(h.asked('hush')).toHaveLength(1);
		expect(h.asked('interrupt'), 'the turn of the other goes on').toEqual([]);
		expect(h.asked('speech_start')).toEqual([{ type: 'speech_start' }]);
		expect(h.queued()).toEqual(['h']);
		h.line('1-4', 'h', 2);
		expect(h.playing(), 'what was on its way is dropped').toBe(false);
		h.cb().onSpeechEnd();
		h.hear({ type: 'delivered', utterances: 1, sent: false });
		await h.tick(QUIET_MS + 2500 + CUE_MS);
		expect(lines(h.asked('speak_up').at(-1))).toEqual(['Two.']);
	});

	it('an answer in the next seconds goes to it, a later one does not', async () => {
		const h = await call();
		h.queue('h', 'May I?');
		await h.tick(QUIET_MS + 1000 + CUE_MS);
		h.line('1-1', 'h', 0);
		h.line('1-2', 'h', 1);
		h.ended();
		h.ended();
		await h.tick(1500);
		h.cb().onSpeechStart();
		h.cb().onMisfire();
		await h.tick(6000);
		h.cb().onSpeechStart();
		expect(h.asked('speech_start')).toEqual([{ type: 'speech_start', to: 'h' }, { type: 'speech_start' }]);
	});

	/** What the page says once its connection is back. */
	async function reconnected(h: Awaited<ReturnType<typeof call>>) {
		h.sockets[0].onclose?.({ code: 1006 } as CloseEvent);
		await h.tick(1000);
		const [, sock] = h.sockets;
		sock.readyState = 1;
		sock.onopen?.(new Event('open'));
		const before = h.sent.length;
		sock.onmessage?.({ data: JSON.stringify({ type: 'resumed', utterances: 0, ticket: '7' }) } as MessageEvent);
		return h.sent.slice(before);
	}

	async function homeAsked() {
		const h = await call();
		h.hear({ type: 'resumed', utterances: 0, ticket: '7' });
		h.queue('h', 'May I delete them?');
		await h.tick(QUIET_MS + 1000 + CUE_MS);
		h.line('1-1', 'h', 0);
		h.line('1-2', 'h', 1);
		h.ended();
		h.ended();
		await h.tick(1500);
		return h;
	}

	it('an answer said again on a new connection still goes to it', async () => {
		const h = await homeAsked();
		h.talk();
		h.cb().onSpeechEnd();
		const again = await reconnected(h);
		expect(again[0]).toEqual({ type: 'speech_start', to: 'h' });
		expect(again.length).toBeGreaterThan(1);
		h.voice.stop();
	});

	it('an answer whose audio had not left yet still goes to it', async () => {
		const h = await homeAsked();
		h.cb().onSpeechStart();
		expect(await reconnected(h)).toEqual([{ type: 'speech_start', to: 'h' }]);
		h.cb().onMisfire();
		h.voice.stop();
	});

	it('knocks once when it cannot be said aloud, and says whose words are in the conversation', async () => {
		for (const error of [false, true]) {
			const h = await call();
			h.queue('h', 'Done.');
			await h.tick(QUIET_MS + 1000 + CUE_MS);
			expect(h.asked('speak_up')).toHaveLength(1);
			if (error) h.hear({ type: 'error', message: 'speech service unreachable' });
			await h.tick(5 * 60_000);
			expect(h.asked('speak_up')).toHaveLength(1);
			expect(h.tones.play.mock.calls.filter(([tone]) => tone === 'aside')).toHaveLength(1);
			expect(h.unheard).toHaveBeenCalledExactlyOnceWith(['h']);
			expect(h.queued()).toEqual([]);
			h.voice.stop();
			expect(h.unheard).toHaveBeenCalledOnce();
		}
	});

	it('says at once what it has when its bubble is tapped, without the sound', async () => {
		const h = await call();
		h.queue('h', 'Done.');
		h.voice.focus('h');
		h.hear({ type: 'session', session_id: 'h', name: 'Home', follows: false });
		expect(lines(h.asked('speak_up')[0])).toEqual(['Done.']);
		expect(h.tones.play).not.toHaveBeenCalled();
	});

	it('names who was not heard when the call ends', async () => {
		const h = await call();
		h.queue('h', 'Done.');
		expect(h.voice.saysNote('Done.')).toBe(true);
		h.voice.stop();
		expect(h.unheard).toHaveBeenCalledExactlyOnceWith(['h']);
		expect(h.voice.saysNote('Done.')).toBe(false);
	});

	it('leaves the reply that came meanwhile to be heard when it is stopped', async () => {
		const h = await call();
		h.queue('h', 'Done.');
		await h.tick(QUIET_MS + 1000 + CUE_MS);
		h.line('1-1', 'h', 0);
		h.line('1-2', 'h', 1);
		h.line('1-3', 'w');
		h.voice.setOthersSpeak(false);
		expect(h.voice.sounding?.text).toBe('1-3');
	});

	describe('the user stops the reading', () => {
		it('of the one they talk with: the turn goes on and the next answer is read', async () => {
			const h = await call();
			h.hear({ type: 'state', state: 'speaking' });
			h.line('1.0', 'w');
			h.line('1.1', 'w');
			expect(h.voice.reading).toBe(true);
			h.voice.stopReading();
			h.hear({ type: 'state', state: 'thinking' });
			expect(h.voice.reading).toBe(false);
			expect(h.asked('skip')).toHaveLength(1);
			expect(h.asked('interrupt')).toEqual([]);
			h.line('1.2', 'w');
			expect(h.voice.reading, 'the rest of it').toBe(false);
			expect(h.voice.active).toBe(true);
			h.line('2.0', 'w');
			expect(h.voice.sounding?.text).toBe('2.0');
		});

		it('of another one: neither that nor what waits behind it comes back', async () => {
			const h = await call();
			h.queue('h', 'The backup is done. It took an hour.');
			await h.tick(QUIET_MS + CUE_MS + 1000);
			expect(h.asked('speak_up')).toHaveLength(1);
			h.line('1.0', 'h', 1);
			expect(h.voice.sounding?.session).toBe('h');
			h.voice.stopReading();
			expect(h.voice.reading).toBe(false);
			expect(h.asked('hush')).toHaveLength(1);
			expect([...h.asked('interrupt'), ...h.asked('skip')], 'the turn of the other goes on').toEqual([]);
			await h.tick(4 * QUIET_MS);
			expect(h.asked('speak_up')).toHaveLength(1);
			h.queue('h', 'And the disk is full.');
			await h.tick(QUIET_MS + CUE_MS + 1000);
			expect(h.asked('speak_up')).toHaveLength(2);
		});
	});
});

describe('the voice goes to another device', () => {
	beforeEach(() => void vi.useFakeTimers());
	afterEach(() => void vi.useRealTimers());

	it('is quiet at once, tells what was not heard, and never comes back by itself', async () => {
		const h = await call();
		expect(h.asked('resume')[0]).toMatchObject({ again: false, device: 'Firefox' });
		expect(h.asked('resume')[0]).not.toHaveProperty('ticket');
		h.hear({ type: 'resumed', utterances: 0, ticket: '7' });
		for (const id of ['1-1', '1-2', '1-3']) h.line(id, 'w');
		h.queue('h', 'Done.', { urgent: true });
		h.ended();
		expect(h.voice.sounding?.text).toBe('1-2');
		h.hear({ type: 'moved', device: 'Chrome · Android' });
		expect(h.playing()).toBe(false);
		expect(h.voice.status).toBe('off');
		expect(h.asked('unheard')).toEqual([
			{ type: 'unheard', last: '1-1', queued: [{ id: expect.any(String), session_id: 'h', text: 'Done.', urgent: true }] }
		]);
		expect(h.left).toHaveBeenCalledExactlyOnceWith('Chrome · Android', false);
		expect(h.unheard, 'the other device says it').not.toHaveBeenCalled();
		await h.tick(5 * 60_000);
		expect(h.sockets).toHaveLength(1);
		expect(h.tones.play).not.toHaveBeenCalled();
	});

	it('tells when the call is over, not when it only reconnects', async () => {
		const h = await call();
		h.hear({ type: 'resumed', utterances: 0, ticket: '7' });
		h.sockets[0].onclose?.({ code: 1006 } as CloseEvent);
		await h.tick(1000);
		expect(h.asked('end')).toEqual([]);
		h.sockets[1].readyState = 1;
		h.sockets[1].onopen?.(new Event('open'));
		h.voice.stop();
		expect(h.asked('end')).toHaveLength(1);
	});

	it('shows its ticket when it only reconnects', async () => {
		const h = await call();
		h.hear({ type: 'resumed', utterances: 0, ticket: '7' });
		h.sockets[0].onclose?.({ code: 1006 } as CloseEvent);
		await h.tick(1000);
		h.sockets[1].readyState = 1;
		h.sockets[1].onopen?.(new Event('open'));
		expect(h.asked('resume')[1]).toMatchObject({ again: true, ticket: '7' });
		h.voice.stop();
	});
});

describe('another voice and name during a call', () => {
	it('count at once over the same connection and microphone', async () => {
		vi.useFakeTimers();
		const h = await call();
		h.world.own = { w: 'milo' };
		h.world.sessions = [{ ...CALLS[0], name: 'Office' }, CALLS[1]];
		h.voice.syncSessions();
		h.voice.syncVoice();
		flushSync();
		expect(h.asked('roster').at(-1)?.sessions).toEqual([
			{ id: 'w', name: 'Office', voice: 'milo' },
			{ id: 'h', name: 'Home', voice: 'juno' }
		]);
		expect(h.asked('roster')).toHaveLength(2);
		expect([h.sockets.length, h.mics.length]).toEqual([1, 1]);
		expect(h.voice.status).toBe('listening');
		h.voice.stop();
		vi.useRealTimers();
	});
});
