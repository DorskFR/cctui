// @vitest-environment happy-dom
// The library's own MicVAD runs here, over a stand-in for the browser's audio.
import type { RealTimeVADOptions } from '@ricky0123/vad-web';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { liveLabel } from '#lib/components/organisms/conversation/liveLabel.ts';
import { DEFAULT_VOICE } from '#lib/settings.svelte.ts';
import { LiveVoice, MIC_WAIT_MS, type SocketLike } from './liveVoice.svelte';
import type { SpeechPlayer } from './player';
import { createVad } from './vad';

vi.mock('#lib/config', () => ({ wsBase: () => 'ws://x/api/v1' }));
vi.mock('@ricky0123/vad-web', async () => {
	const lib = await import('@ricky0123/vad-web/dist/real-time-vad.js');
	const frames = { resume() {}, pause() {}, process: async () => {} };
	const model = { release: async () => {} };
	const Mic = lib.MicVAD as unknown as new (...args: unknown[]) => object;
	return {
		MicVAD: {
			new: async (opts: Partial<RealTimeVADOptions>) =>
				new Mic(
					{ ...lib.getDefaultRealTimeVADOptions('v5'), ...opts, processorType: 'ScriptProcessor' },
					frames,
					model,
					512
				)
		}
	};
});

class FakeNode {
	connect() {}
	disconnect() {}
}
class FakeAudioContext {
	sampleRate = 16_000;
	destination = new FakeNode();
	createScriptProcessor = () => new FakeNode();
	close = async () => {};
	resume = async () => {};
	suspend = async () => {};
}

class Stream {
	open = true;
	getTracks = () => [{ stop: () => (this.open = false) }];
}

/** Each call to `getUserMedia`, answered at once or left to the test. */
const mic = {
	answers: true,
	streams: [] as Stream[],
	pending: [] as { grant(): Stream; refuse(): void }[],
	asked: 0
};
const openStreams = () => mic.streams.filter((s) => s.open).length;

function getUserMedia(): Promise<Stream> {
	mic.asked++;
	const grant = () => {
		const s = new Stream();
		mic.streams.push(s);
		return s;
	};
	if (mic.answers) return Promise.resolve(grant());
	return new Promise((resolve, reject) => {
		mic.pending.push({
			grant: () => {
				const s = grant();
				resolve(s);
				return s;
			},
			refuse: () => reject(new Error('refused'))
		});
	});
}

const settle = () => vi.advanceTimersByTimeAsync(0);

const watching = new Set<unknown>();
let unwatch = () => {};
async function screen(state: 'hidden' | 'visible') {
	Object.defineProperty(document, 'visibilityState', { configurable: true, value: state });
	document.dispatchEvent(new Event('visibilitychange'));
	await settle();
}

let voice: LiveVoice;

/** Live voice that heard once, then was muted and the screen locked. */
async function locked() {
	const sock = { readyState: 1, send() {}, close() {} } as unknown as SocketLike;
	voice = new LiveVoice({
		connect: () => sock,
		vad: createVad,
		player: {
			playing: false,
			level: 0,
			unlock: async () => {},
			stop() {},
			hold() {},
			onIdleChange: () => () => {}
		} as unknown as SpeechPlayer,
		wakeLock: async () => () => {},
		prefs: () => DEFAULT_VOICE
	});
	await voice.start('s');
	sock.onopen?.(new Event('open'));
	await vi.waitFor(() => expect(liveLabel(voice)).toBe('Listening'));
	expect(openStreams()).toBe(1);
	voice.setMuted(true);
	await settle();
	expect(openStreams()).toBe(0);
	await screen('hidden');
	mic.answers = false;
}

beforeEach(() => {
	vi.useFakeTimers();
	vi.spyOn(console, 'log').mockImplementation(() => {});
	vi.stubGlobal('AudioContext', FakeAudioContext);
	vi.stubGlobal('MediaStreamAudioSourceNode', FakeNode);
	vi.stubGlobal('AudioWorkletNode', class {});
	Object.defineProperty(navigator, 'mediaDevices', { configurable: true, value: { getUserMedia } });
	Object.assign(mic, { answers: true, streams: [], pending: [], asked: 0 });
	watching.clear();
	const { addEventListener, removeEventListener } = document;
	document.addEventListener = (type: string, fn: EventListenerOrEventListenerObject) => {
		if (type === 'visibilitychange') watching.add(fn);
		addEventListener.call(document, type, fn);
	};
	document.removeEventListener = (type: string, fn: EventListenerOrEventListenerObject) => {
		if (type === 'visibilitychange') watching.delete(fn);
		removeEventListener.call(document, type, fn);
	};
	unwatch = () => Object.assign(document, { addEventListener, removeEventListener });
});
afterEach(() => {
	voice.stop();
	unwatch();
	vi.restoreAllMocks();
	vi.unstubAllGlobals();
	vi.useRealTimers();
});

describe('unmuting with the screen locked', () => {
	it('says the microphone is not available once it has not answered in time', async () => {
		await locked();
		voice.setMuted(false);
		await settle();
		expect(liveLabel(voice)).toBe('Starting microphone…');
		await vi.advanceTimersByTimeAsync(MIC_WAIT_MS - 1);
		expect(liveLabel(voice)).toBe('Starting microphone…');
		await vi.advanceTimersByTimeAsync(1);
		expect(liveLabel(voice)).toBe('Microphone not responding');
		expect(voice.active).toBe(true);
	});

	it('listens once the page is shown again', async () => {
		await locked();
		voice.setMuted(false);
		await vi.advanceTimersByTimeAsync(MIC_WAIT_MS);
		mic.answers = true;
		await screen('visible');
		expect(openStreams()).toBe(1);
		expect(liveLabel(voice)).toBe('Listening');
		expect(watching.size).toBe(0);
	});

	it('stops a late stream of the call it gave up', async () => {
		await locked();
		voice.setMuted(false);
		await vi.advanceTimersByTimeAsync(MIC_WAIT_MS);
		mic.answers = true;
		await screen('visible');
		expect(mic.asked).toBe(3);
		const late = mic.pending[0].grant();
		await settle();
		expect(late.open).toBe(false);
		expect(openStreams()).toBe(1);
		expect(liveLabel(voice)).toBe('Listening');
	});

	it('listens when the microphone answers late without the page being shown', async () => {
		await locked();
		voice.setMuted(false);
		await vi.advanceTimersByTimeAsync(MIC_WAIT_MS);
		mic.pending[0].grant();
		await settle();
		expect(openStreams()).toBe(1);
		expect(liveLabel(voice)).toBe('Listening');
		expect(watching.size).toBe(0);
	});

	for (const [name, end, label] of [
		['muting', () => voice.setMuted(true), 'Muted'],
		['stopping', () => voice.stop(), null]
	] as const) {
		it(`${name} during the wait cancels it and the retry`, async () => {
			await locked();
			voice.setMuted(false);
			await vi.advanceTimersByTimeAsync(MIC_WAIT_MS / 2);
			expect(watching.size).toBe(1);
			end();
			expect(watching.size).toBe(0);
			await vi.advanceTimersByTimeAsync(MIC_WAIT_MS);
			expect(voice.mic).toBeNull();
			if (label) expect(liveLabel(voice)).toBe(label);
			mic.answers = true;
			await screen('visible');
			expect(mic.asked).toBe(2);
			const late = mic.pending[0].grant();
			await settle();
			expect(late.open).toBe(false);
			expect(openStreams()).toBe(0);
		});
	}

	it('asks again when muted and unmuted after a call that never answered', async () => {
		await locked();
		voice.setMuted(false);
		await vi.advanceTimersByTimeAsync(MIC_WAIT_MS);
		voice.setMuted(true);
		await screen('visible');
		mic.answers = true;
		voice.setMuted(false);
		await settle();
		expect(openStreams()).toBe(1);
		expect(liveLabel(voice)).toBe('Listening');
	});

	it('does not claim to listen when refused, and asks again once shown', async () => {
		await locked();
		voice.setMuted(false);
		await settle();
		mic.pending[0].refuse();
		await settle();
		expect(liveLabel(voice)).toBe('Microphone not responding');
		mic.answers = true;
		await screen('visible');
		expect(openStreams()).toBe(1);
		expect(liveLabel(voice)).toBe('Listening');
	});
});
