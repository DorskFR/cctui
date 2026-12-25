import { describe, expect, it, vi } from 'vitest';
import { ApiError } from '#lib/api.ts';
import { auth } from '#lib/auth.svelte.ts';
import type { VoiceSpeakRequest } from '@bindings/VoiceSpeakRequest';
import { type MediaSourceCtor, type SpeakAudio, type SpeakEnv, speakText } from './speakLine';

class FakeAudio implements SpeakAudio {
	src = '';
	playbackRate = 1;
	currentTime = 0;
	disableRemotePlayback = false;
	onended: (() => void) | null = null;
	onerror: (() => void) | null = null;
	paused = false;
	load = vi.fn();
	#pending: (() => void) | null = null;
	constructor(private readonly startsAtOnce: boolean) {}
	play = vi.fn(
		() =>
			new Promise<void>((resolve, reject) => {
				if (this.startsAtOnce) return resolve();
				this.#pending = () => reject(new DOMException('interrupted', 'AbortError'));
			})
	);
	pause() {
		this.paused = true;
		this.#pending?.();
	}
	removeAttribute(name: string) {
		if (name === 'src') this.src = '';
	}
}

class FakeSourceBuffer extends EventTarget {
	mode = 'segments';
	appended: Uint8Array[] = [];
	removed: [number, number][] = [];
	buffered = { length: 0, start: (_: number) => 0 };
	constructor(private readonly fails: boolean) {
		super();
	}
	appendBuffer(chunk: Uint8Array) {
		this.appended.push(chunk);
		this.buffered.length = 1;
		queueMicrotask(() => this.dispatchEvent(new Event(this.fails ? 'error' : 'updateend')));
	}
	remove(start: number, end: number) {
		this.removed.push([start, end]);
		queueMicrotask(() => this.dispatchEvent(new Event('updateend')));
	}
}

function harness(opts: { type?: string; status?: number; startsAtOnce?: boolean; failAppend?: boolean } = {}) {
	let controller!: ReadableStreamDefaultController<Uint8Array>;
	const body = new ReadableStream<Uint8Array>({
		start: (c) => {
			controller = c;
		}
	});
	const sources: FakeMediaSource[] = [];
	const audios: FakeAudio[] = [];
	const requests: { body: VoiceSpeakRequest; signal: AbortSignal }[] = [];
	const urls: (Blob | MediaSource)[] = [];
	const revoked: string[] = [];
	const failAppend = opts.failAppend ?? false;

	class FakeMediaSource extends EventTarget {
		static isTypeSupported = (t: string) => t === 'audio/mpeg';
		readyState: 'closed' | 'open' | 'ended' = 'closed';
		buffers: FakeSourceBuffer[] = [];
		constructor() {
			super();
			sources.push(this);
		}
		addSourceBuffer(type: string) {
			expect(type).toBe('audio/mpeg');
			const sb = new FakeSourceBuffer(failAppend);
			this.buffers.push(sb);
			return sb;
		}
		endOfStream() {
			this.readyState = 'ended';
		}
	}

	const env: SpeakEnv = {
		fetch: (b, signal) => {
			requests.push({ body: b, signal });
			const res =
				opts.status && opts.status >= 400
					? new Response(JSON.stringify({ error: 'speech service down' }), {
							status: opts.status,
							headers: { 'content-type': 'application/json' }
						})
					: new Response(body, { headers: { 'content-type': opts.type ?? 'audio/mpeg' } });
			return Promise.resolve(res);
		},
		createAudio: () => {
			const a = new FakeAudio(opts.startsAtOnce ?? true);
			audios.push(a);
			return a;
		},
		mediaSource: () => FakeMediaSource as unknown as MediaSourceCtor,
		createUrl: (src) => {
			urls.push(src);
			if (src instanceof FakeMediaSource)
				queueMicrotask(() => {
					src.readyState = 'open';
					src.dispatchEvent(new Event('sourceopen'));
				});
			return `blob:${urls.length}`;
		},
		revokeUrl: (u) => revoked.push(u)
	};
	const sb = () => sources[0]?.buffers[0];
	return { env, controller: () => controller, sources, sb, audios, requests, urls, revoked };
}

const bytes = (...b: number[]) => new Uint8Array(b);

describe('speakText', () => {
	it('starts playing on the first streamed bytes, before the response ends', async () => {
		const h = harness();
		h.controller().enqueue(bytes(1, 2));
		const onend = vi.fn();
		await expect(speakText('a:full', 'long text', { speed: 1.25, onend }, h.env)).resolves.toBe('started');
		const audio = h.audios[0];
		expect(audio.play).toHaveBeenCalledTimes(1);
		expect(audio.src).toBe('blob:1');
		expect(audio.disableRemotePlayback).toBe(true);
		expect(audio.playbackRate).toBe(1.25);
		expect(h.requests[0].body).not.toHaveProperty('speed');
		await vi.waitFor(() => expect(h.sb()?.appended).toHaveLength(1));
		expect(h.sb()?.mode).toBe('sequence');
		expect(h.sources[0].readyState).toBe('open');

		h.controller().enqueue(bytes(3));
		h.controller().close();
		await vi.waitFor(() => expect(h.sources[0].readyState).toBe('ended'));
		expect(h.sb()?.appended.map((c) => [...c])).toEqual([[1, 2], [3]]);
		expect(onend).not.toHaveBeenCalled();
		audio.onended?.();
		expect(onend).toHaveBeenCalledTimes(1);
		expect(h.revoked).toEqual(['blob:1']);
	});

	it('reads the whole response first when the format cannot stream', async () => {
		const h = harness({ type: 'audio/ogg' });
		h.controller().enqueue(bytes(9, 9, 9));
		h.controller().close();
		await expect(speakText('b:quick', 'text', { summarize: true }, h.env)).resolves.toBe('started');
		expect(h.sources).toHaveLength(0);
		expect(h.urls[0]).toBeInstanceOf(Blob);
		expect((h.urls[0] as Blob).size).toBe(3);
		expect(h.requests[0].body).toMatchObject({ text: 'text', summarize: true });
		h.audios[0].onended?.();
	});

	it('a second call with the same key stops the stream and the audio', async () => {
		const h = harness();
		h.controller().enqueue(bytes(1));
		const onend = vi.fn();
		await speakText('c:full', 'text', { onend }, h.env);
		await vi.waitFor(() => expect(h.sb()?.appended).toHaveLength(1));
		await expect(speakText('c:full', 'text', {}, h.env)).resolves.toBe('stopped');
		expect(h.requests).toHaveLength(1);
		expect(h.requests[0].signal.aborted).toBe(true);
		expect(h.audios[0].paused).toBe(true);
		expect(h.audios[0].src).toBe('');
		expect(h.revoked).toEqual(['blob:1']);
		expect(onend).toHaveBeenCalledTimes(1);
	});

	it('a tap while the request is still loading cancels it quietly', async () => {
		const h = harness();
		h.env.fetch = (b, signal) =>
			new Promise((_, reject) => {
				h.requests.push({ body: b, signal });
				signal.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')));
			});
		const first = speakText('d:quick', 'text', {}, h.env);
		await expect(speakText('d:quick', 'text', {}, h.env)).resolves.toBe('stopped');
		await expect(first).resolves.toBe('stopped');
		expect(h.requests).toHaveLength(1);
		expect(h.requests[0].signal.aborted).toBe(true);
		expect(h.audios).toHaveLength(0);
	});

	it('another line takes over from the one playing', async () => {
		const a = harness();
		a.controller().enqueue(bytes(1));
		const endA = vi.fn();
		await speakText('e:quick', 'a', { onend: endA }, a.env);
		const b = harness();
		b.controller().enqueue(bytes(2));
		await expect(speakText('f:quick', 'b', {}, b.env)).resolves.toBe('started');
		expect(endA).toHaveBeenCalledTimes(1);
		expect(a.requests[0].signal.aborted).toBe(true);
		expect(a.audios[0].paused).toBe(true);
		b.audios[0].onended?.();
	});

	it('reports the server error', async () => {
		const h = harness({ status: 502 });
		const err = await speakText('g:full', 'text', {}, h.env).catch((e) => e);
		expect(err).toBeInstanceOf(ApiError);
		expect(err).toMatchObject({ status: 502, message: 'speech service down' });
		expect(h.audios).toHaveLength(0);
	});

	it('a 401 ends the session like any other api call', async () => {
		const loggedOut = vi.spyOn(auth, 'markLoggedOut').mockImplementation(() => {});
		const h = harness({ status: 401 });
		const onend = vi.fn();
		const err = await speakText('j:full', 'text', { onend }, h.env).catch((e) => e);
		expect(err).toBeInstanceOf(ApiError);
		expect(err).toMatchObject({ status: 401 });
		expect(loggedOut).toHaveBeenCalledTimes(1);
		expect(onend).toHaveBeenCalledTimes(1);
		expect(h.audios).toHaveLength(0);
		loggedOut.mockRestore();
	});

	it('a stream that breaks before playback starts reports the failure', async () => {
		const h = harness({ startsAtOnce: false, failAppend: true });
		h.controller().enqueue(bytes(1));
		const onend = vi.fn();
		const err = await speakText('h:full', 'text', { onend }, h.env).catch((e) => e);
		expect(err).toBeInstanceOf(Error);
		expect(String(err.message)).toContain('error');
		expect(onend).toHaveBeenCalledTimes(1);
		expect(h.audios[0].paused).toBe(true);
	});

	it('drops audio played long ago so a long read stays within the buffer quota', async () => {
		const h = harness();
		h.controller().enqueue(bytes(1));
		await speakText('i:full', 'text', {}, h.env);
		await vi.waitFor(() => expect(h.sb()?.appended).toHaveLength(1));
		h.audios[0].currentTime = 100;
		h.controller().enqueue(bytes(2));
		await vi.waitFor(() => expect(h.sb()?.appended).toHaveLength(2));
		expect(h.sb()?.removed).toEqual([[0, 70]]);
		h.audios[0].onended?.();
	});
});
