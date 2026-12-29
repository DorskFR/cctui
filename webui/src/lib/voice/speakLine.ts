/** Read one message aloud through `/voice/speak`; a second call with the
 *  same key while it loads or plays stops it instead. Where the browser can
 *  stream the audio format, playback starts on the first bytes. */
import { apiFetch, throwApiError } from '#lib/api.ts';
import { apiBase } from '#lib/config.ts';
import type { VoiceSpeakRequest } from '@bindings/VoiceSpeakRequest';
import { routeToSpeaker } from './devices';
import { playsAloud } from './playback';
import { type AudioLike, releaseAudio } from './player';

export interface SpeakAudio extends AudioLike {
	currentTime: number;
	disableRemotePlayback?: boolean;
}

export interface MediaSourceCtor {
	new (): MediaSource;
	isTypeSupported(type: string): boolean;
}

export interface SpeakEnv {
	fetch: (body: VoiceSpeakRequest, signal: AbortSignal) => Promise<Response>;
	createAudio: () => SpeakAudio;
	mediaSource: () => MediaSourceCtor | undefined;
	createUrl: (src: Blob | MediaSource) => string;
	revokeUrl: (url: string) => void;
}

const browserEnv: SpeakEnv = {
	fetch: (body, signal) =>
		apiFetch(`${apiBase()}/voice/speak`, {
			method: 'POST',
			headers: { 'content-type': 'application/json' },
			body: JSON.stringify(body),
			signal
		}),
	createAudio: () => new Audio(),
	mediaSource: () => {
		const g = globalThis as { MediaSource?: MediaSourceCtor; ManagedMediaSource?: MediaSourceCtor };
		return g.MediaSource ?? g.ManagedMediaSource;
	},
	createUrl: (src) => URL.createObjectURL(src),
	revokeUrl: (url) => URL.revokeObjectURL(url)
};

const KEEP_BEHIND_S = 30;

interface Current {
	key: string;
	env: SpeakEnv;
	abort: AbortController;
	audio: SpeakAudio | null;
	url: string | null;
	failure?: unknown;
	onend: () => void;
}

let current: Current | null = null;

function stopCurrent() {
	const cur = current;
	if (!cur) return;
	current = null;
	playsAloud(cur, false);
	cur.abort.abort();
	if (cur.audio) releaseAudio(cur.audio);
	if (cur.url) cur.env.revokeUrl(cur.url);
	cur.onend();
}

function settled(target: EventTarget, ok: string, fail: string): Promise<void> {
	return new Promise((resolve, reject) => {
		const onOk = () => {
			target.removeEventListener(fail, onFail);
			resolve();
		};
		const onFail = () => {
			target.removeEventListener(ok, onOk);
			reject(new Error(`audio stream ${fail}`));
		};
		target.addEventListener(ok, onOk, { once: true });
		target.addEventListener(fail, onFail, { once: true });
	});
}

async function append(sb: SourceBuffer, chunk: Uint8Array, audio: SpeakAudio) {
	const played = sb.buffered.length ? audio.currentTime - sb.buffered.start(0) : 0;
	if (played > 2 * KEEP_BEHIND_S) {
		const done = settled(sb, 'updateend', 'error');
		sb.remove(sb.buffered.start(0), audio.currentTime - KEEP_BEHIND_S);
		await done;
	}
	const done = settled(sb, 'updateend', 'error');
	sb.appendBuffer(chunk as Uint8Array<ArrayBuffer>);
	await done;
}

async function feed(ms: MediaSource, type: string, body: ReadableStream<Uint8Array>, mine: Current) {
	const reader = body.getReader();
	try {
		if (ms.readyState !== 'open') await settled(ms, 'sourceopen', 'sourceclose');
		const sb = ms.addSourceBuffer(type);
		sb.mode = 'sequence';
		for (;;) {
			const { done, value } = await reader.read();
			if (current !== mine) return;
			if (done) break;
			if (mine.audio) await append(sb, value, mine.audio);
		}
		if (ms.readyState === 'open') ms.endOfStream();
	} catch (e) {
		if (current !== mine) return;
		mine.failure = e;
		stopCurrent();
	} finally {
		reader.cancel().catch(() => {});
	}
}

export async function speakText(
	key: string,
	text: string,
	opts: {
		voice?: string;
		speed?: number;
		summarize?: boolean;
		speaker?: string;
		onend?: () => void;
	} = {},
	env: SpeakEnv = browserEnv
): Promise<'started' | 'stopped'> {
	if (current?.key === key) {
		stopCurrent();
		return 'stopped';
	}
	stopCurrent();
	const mine: Current = {
		key,
		env,
		abort: new AbortController(),
		audio: null,
		url: null,
		onend: opts.onend ?? (() => {})
	};
	current = mine;
	const body: VoiceSpeakRequest = {
		text,
		voice: opts.voice,
		summarize: opts.summarize
	};
	try {
		const res = await env.fetch(body, mine.abort.signal);
		if (!res.ok) await throwApiError(res);
		if (current !== mine) return 'stopped';
		const audio = env.createAudio();
		mine.audio = audio;
		routeToSpeaker(audio, opts.speaker);
		const type = res.headers.get('content-type') ?? '';
		const Source = env.mediaSource();
		if (Source && res.body && type && Source.isTypeSupported(type)) {
			const ms = new Source();
			audio.disableRemotePlayback = true;
			mine.url = env.createUrl(ms);
			audio.src = mine.url;
			void feed(ms, type, res.body, mine);
		} else {
			const blob = await res.blob();
			if (current !== mine) return 'stopped';
			mine.url = env.createUrl(blob);
			audio.src = mine.url;
		}
		audio.playbackRate = opts.speed ?? 1;
		const done = () => {
			if (current === mine) stopCurrent();
		};
		audio.onended = done;
		audio.onerror = done;
		playsAloud(mine, true, stopCurrent);
		await audio.play();
	} catch (e) {
		if (current === mine) {
			stopCurrent();
			throw e;
		}
		if (mine.failure) throw mine.failure;
		return 'stopped';
	}
	return current === mine ? 'started' : 'stopped';
}
