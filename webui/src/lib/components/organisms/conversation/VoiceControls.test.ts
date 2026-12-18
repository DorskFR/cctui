// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import Host from './VoiceControls.host.test.svelte';
import { HOLD_MS, MIN_CLIP_MS } from '#lib/voice/tapHold.ts';
import { GHOST_CLICK_MS, MIC_DEADLINE_MS, WAVE_BARS, barHeight } from '#lib/voice/dictationSession.svelte.ts';

const { postForm, toast } = vi.hoisted(() => ({
	postForm: vi.fn(async (_p: string, _f: FormData, _o?: { signal?: AbortSignal }) => ({
		text: 'hello there'
	})),
	toast: { error: vi.fn(), info: vi.fn() }
}));
vi.mock('#lib/api.ts', () => ({ api: { postForm }, errMessage: (e: unknown) => String(e) }));
vi.mock('#lib/toast.svelte.ts', () => ({ toasts: toast }));

class FakeRecorder {
	state = 'inactive';
	mimeType = 'audio/webm';
	ondataavailable: ((e: { data: Blob }) => void) | null = null;
	onstop: (() => void) | null = null;
	static isTypeSupported = () => true;
	start() {
		this.state = 'recording';
	}
	stop() {
		this.state = 'inactive';
		this.ondataavailable?.({ data: new Blob(['x'.repeat(100)]) });
		this.onstop?.();
	}
}

let comp: ReturnType<typeof mount> | null = null;
const ondictated = vi.fn();
const NOW = Date.parse('2026-10-23T10:00:00Z');

beforeEach(() => {
	vi.useFakeTimers();
	vi.setSystemTime(NOW);
	vi.stubGlobal('navigator', {
		mediaDevices: { getUserMedia: async () => ({ getTracks: () => [{ stop: vi.fn() }] }) }
	});
	vi.stubGlobal('MediaRecorder', FakeRecorder);
	postForm.mockClear();
	ondictated.mockClear();
	toast.info.mockClear();
	toast.error.mockClear();
	comp = mount(Host, { target: document.body, props: { ondictated } });
	flushSync();
});

afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	vi.useRealTimers();
	vi.unstubAllGlobals();
});

const mic = () => document.querySelector<HTMLButtonElement>('button[aria-label^="Dictate"]')!;
const recordingPanel = () => document.querySelector<HTMLElement>('[data-journey="voice-recording"]');
const confirm = () => document.querySelector<HTMLButtonElement>('button[aria-label="Stop and send"]')!;
const fire = (el: Element, type: string) => {
	el.dispatchEvent(new Event(type, { bubbles: true, cancelable: true }));
	flushSync();
};
const settle = async () => {
	for (let i = 0; i < 6; i++) await Promise.resolve();
	flushSync();
};
const press = async (ms: number) => {
	fire(mic(), 'pointerdown');
	await settle();
	vi.advanceTimersByTime(ms);
	fire(mic(), 'pointerup');
	await settle();
};

describe('VoiceControls dictation gestures', () => {
	it('a tap starts recording inline: cancel, waveform, timer and confirm', async () => {
		await press(80);
		const bar = recordingPanel();
		expect(bar?.dataset.phase).toBe('recording');
		expect(mic().getAttribute('aria-pressed')).toBe('true');
		expect(bar?.querySelector('button[aria-label="Discard recording"]')).not.toBeNull();
		expect(bar?.querySelector('.wave')).not.toBeNull();
		expect(bar?.textContent).toContain('0:00');
		expect(bar?.querySelector('button[aria-label="Stop and send"]')).not.toBeNull();
		expect(postForm).not.toHaveBeenCalled();
	});

	it('confirm stops, transcribes and hands the text over', async () => {
		await press(80);
		vi.advanceTimersByTime(5000);
		fire(confirm(), 'click');
		await settle();
		expect(recordingPanel()).toBeNull();
		expect(postForm).toHaveBeenCalledTimes(1);
		expect(ondictated).toHaveBeenCalledWith('hello there', false);
	});

	it('a second tap on the mic stops and sends too', async () => {
		await press(80);
		vi.advanceTimersByTime(5000);
		await press(80);
		expect(recordingPanel()).toBeNull();
		expect(ondictated).toHaveBeenCalledWith('hello there', false);
	});

	it('shows a running timer', async () => {
		await press(80);
		vi.advanceTimersByTime(61_250);
		flushSync();
		expect(recordingPanel()?.textContent).toContain('1:01');
	});

	it('shows a "Transcribing…" state until the transcript is back, with discard still enabled', async () => {
		let reply: (v: { text: string }) => void = () => {};
		postForm.mockImplementationOnce(() => new Promise<{ text: string }>((r) => (reply = r)));
		await press(80);
		vi.advanceTimersByTime(3000);
		fire(confirm(), 'click');
		await settle();
		expect(recordingPanel()?.dataset.phase).toBe('transcribing');
		expect(recordingPanel()?.textContent).toContain('Transcribing…');
		expect(recordingPanel()?.querySelector('.wave')).toBeNull();
		expect(confirm().disabled).toBe(true);
		expect(confirm().classList.contains('btn-primary')).toBe(false);
		expect(recordingPanel()?.querySelector('.busy [data-tsu="Spinner"]')).not.toBeNull();
		expect(mic().getAttribute('aria-busy')).not.toBe('true');
		expect(document.querySelector<HTMLButtonElement>('button[aria-label="Discard recording"]')?.disabled).toBe(
			false
		);
		reply({ text: 'late words' });
		await settle();
		expect(recordingPanel()).toBeNull();
		expect(ondictated).toHaveBeenCalledWith('late words', false);
	});

	it('discard while transcribing aborts the request and drops the late transcript', async () => {
		let signal: AbortSignal | undefined;
		let reply: (v: { text: string }) => void = () => {};
		postForm.mockImplementationOnce(
			(_p: string, _f: FormData, opts?: { signal?: AbortSignal }) =>
				new Promise<{ text: string }>((r) => {
					signal = opts?.signal;
					reply = r;
				})
		);
		await press(80);
		vi.advanceTimersByTime(3000);
		fire(confirm(), 'click');
		await settle();
		expect(recordingPanel()?.dataset.phase).toBe('transcribing');
		fire(document.querySelector('button[aria-label="Discard recording"]')!, 'click');
		expect(recordingPanel()).toBeNull();
		expect(signal?.aborted).toBe(true);
		reply({ text: 'too late' });
		await settle();
		expect(ondictated).not.toHaveBeenCalled();
		expect(toast.error).not.toHaveBeenCalled();
	});

	it('a hold past the threshold sends on release', async () => {
		await press(HOLD_MS + 2000);
		expect(recordingPanel()).toBeNull();
		expect(postForm).toHaveBeenCalledTimes(1);
		expect(ondictated).toHaveBeenCalledWith('hello there', false);
	});

	it('a hold ends on a release anywhere, even once the mic is covered', async () => {
		fire(mic(), 'pointerdown');
		await settle();
		vi.advanceTimersByTime(HOLD_MS + 2000);
		fire(document.body, 'pointerup');
		await settle();
		expect(recordingPanel()).toBeNull();
		expect(ondictated).toHaveBeenCalledWith('hello there', false);
	});

	it('a quick double tap sends nothing and shows no empty-clip notice', async () => {
		await press(40);
		vi.advanceTimersByTime(MIN_CLIP_MS - 200);
		await press(40);
		expect(recordingPanel()).toBeNull();
		expect(postForm).not.toHaveBeenCalled();
		expect(ondictated).not.toHaveBeenCalled();
		expect(toast.info).not.toHaveBeenCalled();
	});

	it('cancel drops the recording without transcribing', async () => {
		await press(80);
		vi.advanceTimersByTime(3000);
		fire(document.querySelector('button[aria-label="Discard recording"]')!, 'click');
		await settle();
		expect(recordingPanel()).toBeNull();
		expect(postForm).not.toHaveBeenCalled();
	});

	it('a long press on the mic opens no context menu', () => {
		const e = new Event('contextmenu', { bubbles: true, cancelable: true });
		mic().dispatchEvent(e);
		expect(e.defaultPrevented).toBe(true);
	});

	it('a tap that lingers short of the hold time keeps recording until confirmed', async () => {
		await press(HOLD_MS - 50);
		expect(recordingPanel()).not.toBeNull();
		vi.advanceTimersByTime(30_000);
		fire(confirm(), 'click');
		await settle();
		expect(recordingPanel()).toBeNull();
		expect(postForm).toHaveBeenCalledTimes(1);
		expect(ondictated).toHaveBeenCalledWith('hello there', false);
	});

	it('the keyboard toggles recording', async () => {
		mic().dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true }));
		await settle();
		expect(recordingPanel()).not.toBeNull();
		vi.advanceTimersByTime(2000);
		mic().dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
		await settle();
		expect(recordingPanel()).toBeNull();
		expect(ondictated).toHaveBeenCalledWith('hello there', false);
	});

	it('renders one mic and no caret menu', () => {
		const bar = document.querySelector('[data-journey="voice-controls"]') as HTMLElement;
		expect([...bar.querySelectorAll('button')].map((b) => b.getAttribute('aria-label'))).toEqual([
			mic().getAttribute('aria-label')
		]);
		expect(document.querySelector('button[aria-label="More voice options"]')).toBeNull();
	});
});

function quietRoom() {
	vi.stubGlobal(
		'AudioContext',
		function (this: Record<string, unknown>) {
			this.state = 'running';
			this.resume = async () => {};
			this.close = async () => {};
			this.createAnalyser = () => ({ fftSize: 0, getFloatTimeDomainData: (f: Float32Array) => f.fill(0) });
			this.createMediaStreamSource = () => ({ connect: () => {} });
		}
	);
}

describe('VoiceControls recording waveform', () => {
	function room(level: number) {
		vi.stubGlobal(
			'AudioContext',
			function (this: Record<string, unknown>) {
				this.state = 'running';
				this.resume = async () => {};
				this.close = async () => {};
				this.createAnalyser = () => ({
					fftSize: 0,
					getFloatTimeDomainData: (f: Float32Array) => f.fill(level)
				});
				this.createMediaStreamSource = () => ({ connect: () => {} });
			}
		);
	}
	const bars = () => [...(recordingPanel()?.querySelectorAll<HTMLElement>('.wave i') ?? [])];

	it('follows the microphone level, newest bar last', async () => {
		room(0.09);
		await press(80);
		vi.advanceTimersByTime(500);
		flushSync();
		expect(recordingPanel()?.querySelector('.wave.metered')).not.toBeNull();
		expect(bars()).toHaveLength(WAVE_BARS);
		const scale = (el?: HTMLElement) => Number(el?.style.transform.match(/scaleY\((.+)\)/)?.[1]);
		expect(scale(bars().at(-1))).toBeCloseTo(barHeight(0.09));
		expect(bars()[0].style.transform).toBe('scaleY(0.08)');
	});

	it('falls back to the animated waveform where the level cannot be read', async () => {
		vi.stubGlobal('AudioContext', undefined);
		await press(80);
		vi.advanceTimersByTime(500);
		flushSync();
		expect(recordingPanel()?.querySelector('.wave')).not.toBeNull();
		expect(recordingPanel()?.querySelector('.wave.metered')).toBeNull();
		expect(bars()).toHaveLength(WAVE_BARS);
		expect(bars()[0].style.transform).toBe('');
	});
});

describe('VoiceControls microphone start', () => {
	let level = 0;
	beforeEach(() => {
		level = 0;
		vi.stubGlobal(
			'AudioContext',
			function (this: Record<string, unknown>) {
				this.state = 'running';
				this.resume = async () => {};
				this.close = async () => {};
				this.createAnalyser = () => ({ fftSize: 0, getFloatTimeDomainData: (f: Float32Array) => f.fill(level) });
				this.createMediaStreamSource = () => ({ connect: () => {} });
			}
		);
	});
	const status = () => recordingPanel()?.querySelector('.mic-state')?.textContent?.trim();

	it('says the microphone is starting, with no waveform, until audio flows', async () => {
		await press(80);
		vi.advanceTimersByTime(500);
		flushSync();
		expect(recordingPanel()?.dataset.mic).toBe('starting');
		expect(status()).toBe('Starting microphone…');
		expect(recordingPanel()?.querySelector('.wave')).toBeNull();
		expect(recordingPanel()?.querySelector('.timer')?.textContent).toBe('0:00');
		level = 0.05;
		vi.advanceTimersByTime(100);
		flushSync();
		expect(recordingPanel()?.dataset.mic).toBe('live');
		expect(status()).toBeUndefined();
		expect(recordingPanel()?.querySelector('.wave.metered')).not.toBeNull();
		expect(recordingPanel()?.querySelector('.timer')?.textContent).toBe('0:00');
	});

	it('says the microphone is not responding when no audio comes before the deadline', async () => {
		await press(80);
		vi.advanceTimersByTime(MIC_DEADLINE_MS + 100);
		flushSync();
		expect(recordingPanel()?.dataset.mic).toBe('silent');
		expect(status()).toBe('Microphone not responding');
		expect(recordingPanel()?.querySelector('.wave')).toBeNull();
		level = 0.05;
		vi.advanceTimersByTime(100);
		flushSync();
		expect(recordingPanel()?.dataset.mic).toBe('live');
		expect(recordingPanel()?.querySelector('.wave.metered')).not.toBeNull();
	});

	it('starts over on the next recording', async () => {
		level = 0.05;
		await press(80);
		vi.advanceTimersByTime(100);
		flushSync();
		expect(recordingPanel()?.dataset.mic).toBe('live');
		vi.advanceTimersByTime(GHOST_CLICK_MS);
		fire(document.querySelector('button[aria-label="Discard recording"]')!, 'click');
		await settle();
		level = 0;
		await press(80);
		expect(recordingPanel()?.dataset.mic).toBe('starting');
	});
});

describe('VoiceControls clicks are not holds', () => {
	it('a 600 ms click keeps recording', async () => {
		await press(600);
		expect(recordingPanel()).not.toBeNull();
		expect(postForm).not.toHaveBeenCalled();
	});

	it('a long silent press is a tap and keeps recording', async () => {
		quietRoom();
		await press(HOLD_MS + 500);
		expect(recordingPanel()).not.toBeNull();
		expect(postForm).not.toHaveBeenCalled();
	});

	it('a short silent clip is dropped without a notice', async () => {
		quietRoom();
		await press(80);
		vi.advanceTimersByTime(800);
		await press(80);
		expect(recordingPanel()).toBeNull();
		expect(postForm).not.toHaveBeenCalled();
		expect(toast.info).not.toHaveBeenCalled();
	});

	it('a long recording that comes back empty still says nothing was heard', async () => {
		postForm.mockResolvedValueOnce({ text: '' });
		await press(80);
		vi.advanceTimersByTime(4000);
		await press(80);
		expect(postForm).toHaveBeenCalledTimes(1);
		expect(toast.info).toHaveBeenCalledTimes(1);
	});
});

describe('VoiceControls one button: tap to record, tap again for live voice', () => {
	const onlive = vi.fn();
	const voiceButton = () => document.querySelector<HTMLButtonElement>('[data-journey="voice-controls"] button')!;
	const tapVoice = async (ms = 80) => {
		fire(voiceButton(), 'pointerdown');
		await settle();
		vi.advanceTimersByTime(ms);
		fire(document.body, 'pointerup');
		await settle();
	};

	beforeEach(() => {
		onlive.mockClear();
		if (comp) unmount(comp);
		document.body.innerHTML = '';
		comp = mount(Host, { target: document.body, props: { ondictated, onlive } });
		flushSync();
	});

	it('the first tap records into the composer; the same button then offers voice mode', async () => {
		expect(voiceButton().getAttribute('aria-label')).toMatch(/^Dictate .*tap again for voice mode/);
		expect(voiceButton().dataset.mode).toBe('dictate');
		await tapVoice();
		expect(recordingPanel()?.dataset.phase).toBe('recording');
		expect(voiceButton().getAttribute('aria-label')).toBe('Switch to voice mode');
		expect(voiceButton().dataset.mode).toBe('live');
		expect(onlive).not.toHaveBeenCalled();
		expect(confirm().classList.contains('btn-pill')).toBe(false);
	});

	it('tapping the same spot again drops the clip and switches to live voice', async () => {
		await tapVoice();
		vi.advanceTimersByTime(3000);
		const spot = voiceButton();
		await tapVoice();
		expect(voiceButton()).toBe(spot);
		expect(onlive).toHaveBeenCalledTimes(1);
		expect(recordingPanel()).toBeNull();
		expect(postForm).not.toHaveBeenCalled();
		expect(ondictated).not.toHaveBeenCalled();
		expect(voiceButton().dataset.mode).toBe('dictate');
	});

	it('the recording bar keeps cancel and confirm', async () => {
		await tapVoice();
		vi.advanceTimersByTime(3000);
		fire(confirm(), 'click');
		await settle();
		expect(ondictated).toHaveBeenCalledWith('hello there', false);
		expect(onlive).not.toHaveBeenCalled();
		await tapVoice();
		vi.advanceTimersByTime(GHOST_CLICK_MS);
		fire(document.querySelector('button[aria-label="Discard recording"]')!, 'click');
		await settle();
		expect(recordingPanel()).toBeNull();
		expect(onlive).not.toHaveBeenCalled();
	});

	it('a hold still talks and sends on release, without going live', async () => {
		await tapVoice(HOLD_MS + 2000);
		expect(ondictated).toHaveBeenCalledWith('hello there', false);
		expect(onlive).not.toHaveBeenCalled();
	});

	it('the keyboard follows the same flow', async () => {
		const key = (k: string) =>
			voiceButton().dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
		key(' ');
		await settle();
		expect(recordingPanel()).not.toBeNull();
		key('Enter');
		await settle();
		expect(onlive).toHaveBeenCalledTimes(1);
		expect(recordingPanel()).toBeNull();
	});
});
