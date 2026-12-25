import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DEFAULT_VOICE } from '#lib/settings.svelte.ts';
import { LiveVoice, type LiveVoiceDeps, type SocketLike } from './liveVoice.svelte';
import type { VadCallbacks } from './vad';

vi.mock('#lib/config', () => ({ wsBase: () => 'ws://x/api/v1' }));

class FakeSocket implements SocketLike {
	binaryType: BinaryType = 'blob';
	readyState = 0;
	onopen: ((ev: Event) => void) | null = null;
	onclose: ((ev: CloseEvent) => void) | null = null;
	onerror: ((ev: Event) => void) | null = null;
	onmessage: ((ev: MessageEvent) => void) | null = null;
	send() {}
	close() {
		this.readyState = 3;
	}
	open() {
		this.readyState = 1;
		this.onopen?.(new Event('open'));
	}
	frame(msg: object) {
		this.onmessage?.({ data: JSON.stringify(msg) } as MessageEvent);
	}
}

const CALLS = [
	{ id: 'a', name: 'Work', color: 0 },
	{ id: 'b', name: 'Home', color: 1 }
];

/** A call, and the session each of its placeholders stands in. */
async function call(sessions = CALLS) {
	const sockets: FakeSocket[] = [];
	let cb: VadCallbacks | undefined;
	const written = new Map<string, string>();
	const deps = {
		connect: () => {
			sockets.push(new FakeSocket());
			return sockets.at(-1) as FakeSocket;
		},
		vad: async (c: VadCallbacks) => {
			cb = c;
			return { start: vi.fn(), pause: vi.fn(), destroy: vi.fn() };
		},
		player: Object.fromEntries(
			['unlock', 'begin', 'chunk', 'end', 'stop', 'skip', 'hold', 'onLine', 'onIdleChange'].map((k) => [k, vi.fn()])
		),
		wakeLock: async () => () => {},
		prefs: () => ({ ...DEFAULT_VOICE, sessions }),
		writing: (of: string, id: string | null) => void (id ? written.set(of, id) : written.delete(of)),
		handed: vi.fn(),
		received: vi.fn(),
		undelivered: vi.fn(),
		notSent: vi.fn(),
		chunker: { sampleRate: 1000, minPartMs: 100, pauseMs: 20, maxPartMs: 300, preRollMs: 50 }
	};
	const voice = new LiveVoice(deps as unknown as LiveVoiceDeps);
	void voice.start('a');
	sockets[0].open();
	for (let i = 0; i < 6; i++) await Promise.resolve();
	sockets[0].frame({ type: 'resumed', utterances: 0 });
	return {
		voice,
		deps,
		tell: (msg: object) => sockets.at(-1)?.frame(msg),
		sockets,
		speak: () => {
			cb?.onFrame(new Float32Array([0.1, 0.1]), 0.9);
			cb?.onSpeechStart();
			cb?.onSpeechEnd();
		},
		start: () => cb?.onSpeechStart(),
		in: () => [...written.values()]
	};
}

const handed = { type: 'handed', session_id: 'a', turn_id: 't', text: 'Go.' };

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

describe('the placeholder of what is being written down', () => {
	it('stands from the end of the utterance until the message has left', async () => {
		const c = await call();
		c.start();
		expect(c.in()).toEqual([]);
		c.speak();
		expect(c.in()).toEqual(['a']);
		c.tell({ type: 'transcript', text: 'Go.' });
		expect(c.in(), 'it waits for more speech').toEqual(['a']);
		c.tell(handed);
		expect(c.in()).toEqual([]);
		expect(c.deps.handed).toHaveBeenCalledWith(handed);
		c.tell({ type: 'delivered', utterances: 1, sent: true, quiet: true });
		expect(c.in()).toEqual([]);
		c.tell({ type: 'received', session_id: 'a', turn_id: 't' });
		expect(c.deps.received).toHaveBeenCalledWith('a', 't');
	});

	it.each([
		['nothing was understood', { type: 'delivered', utterances: 1, sent: false }],
		['it was a command', { type: 'delivered', utterances: 1, sent: true, quiet: true }],
		['the server asks whom it is for', { type: 'ask', text: 'Go.', sessions: ['a', 'b'] }],
		['it could not even be kept', { type: 'undelivered', session_id: 'a', text: 'Go.' }]
	])('goes when %s', async (_, msg) => {
		const c = await call();
		c.speak();
		c.tell(msg);
		expect(c.in()).toEqual([]);
	});

	it('of a second utterance outlasts the first', async () => {
		const c = await call();
		c.speak();
		c.speak();
		c.tell(handed);
		c.tell({ type: 'delivered', utterances: 1, sent: true, quiet: true });
		expect(c.in()).toEqual(['a']);
		c.tell({ type: 'delivered', utterances: 2, sent: false });
		expect(c.in()).toEqual([]);
	});

	it('follows the words to the session they are for', async () => {
		const c = await call();
		c.speak();
		c.tell({ type: 'session', session_id: 'b', name: 'Home' });
		expect(c.in()).toEqual(['b']);
		c.tell({ type: 'delivered', utterances: 1, sent: true });
		expect(c.in()).toEqual([]);
	});

	it('goes on over a lost connection, until the next one has it', async () => {
		const c = await call();
		c.speak();
		const [first] = c.sockets;
		first.readyState = 3;
		first.onclose?.({} as CloseEvent);
		expect(c.in()).toEqual(['a']);
		vi.advanceTimersByTime(300);
		c.sockets[1].open();
		c.tell(handed);
		c.tell({ type: 'resumed', utterances: 1 });
		expect(c.in()).toEqual([]);
		expect(c.deps.handed).toHaveBeenCalledTimes(1);
	});

	it('stays for the last words of a call that is over, and none after a stop', async () => {
		const c = await call();
		c.speak();
		c.voice.finish();
		expect(c.in()).toEqual(['a']);
		c.tell(handed);
		expect(c.in()).toEqual([]);
		expect(c.deps.handed).toHaveBeenCalledTimes(1);
		const d = await call();
		d.speak();
		d.voice.stop();
		expect(d.in()).toEqual([]);
	});

	it('says which message a lost one was', async () => {
		const c = await call();
		c.speak();
		c.tell({ type: 'undelivered', session_id: 'a', text: 'Go.', turn_id: 't' });
		expect(c.deps.undelivered).toHaveBeenCalledWith('a', 'Go.', 't');
		expect(c.in(), 'that was an earlier one').toEqual(['a']);
	});
});
