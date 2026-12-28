// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';

const { postForm, query, voice } = vi.hoisted(() => ({
	postForm: vi.fn(async (_p: string, _f: FormData, _o?: { signal?: AbortSignal }) => ({
		text: 'fix the login bug'
	})),
	query: { data: undefined as { stt: boolean; tts: boolean } | undefined },
	voice: { micId: null, language: 'auto', autoSend: false }
}));
vi.mock('#lib/voice/wakeSpeech.ts', () => ({ wakeSpeech: vi.fn() }));
vi.mock('#lib/api.ts', () => ({ api: { postForm }, errMessage: (e: unknown) => String(e) }));
vi.mock('#lib/toast.svelte.ts', () => ({ toasts: { error: vi.fn(), info: vi.fn() } }));
vi.mock('#lib/queries/index.ts', () => ({ useVoiceConfig: () => query }));
vi.mock('#lib/settings.svelte.ts', () => ({ settings: { voice } }));

import SpawnDictation from './SpawnDictation.svelte';
import { GHOST_CLICK_MS } from '#lib/voice/dictationSession.svelte.ts';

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
let sf: { form: { prompt: string }; promptEl: null; busy: boolean; submit: ReturnType<typeof vi.fn> };
let submitted: string[] = [];

beforeEach(() => {
	vi.useFakeTimers();
	vi.stubGlobal('navigator', {
		mediaDevices: { getUserMedia: async () => ({ getTracks: () => [{ stop: vi.fn() }] }) }
	});
	vi.stubGlobal('MediaRecorder', FakeRecorder);
	postForm.mockClear();
	voice.autoSend = false;
	submitted = [];
	sf = {
		form: { prompt: '' },
		promptEl: null,
		busy: false,
		submit: vi.fn(async () => {
			submitted.push(sf.form.prompt.trim());
		})
	};
});

afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	vi.useRealTimers();
	vi.unstubAllGlobals();
});

function render(caps: { stt: boolean; tts: boolean }) {
	query.data = caps;
	comp = mount(SpawnDictation, { target: document.body, props: { sf: sf as never } });
	flushSync();
}

const mic = () => document.querySelector<HTMLButtonElement>('button[aria-label^="Dictate"]');
const fire = (el: Element, type: string) => {
	el.dispatchEvent(new Event(type, { bubbles: true, cancelable: true }));
	flushSync();
};
const settle = async () => {
	for (let i = 0; i < 8; i++) await Promise.resolve();
	flushSync();
};
const tap = async () => {
	fire(mic()!, 'pointerdown');
	await settle();
	vi.advanceTimersByTime(80);
	fire(document.body, 'pointerup');
	await settle();
};
const dictate = async () => {
	await tap();
	vi.advanceTimersByTime(3000);
	fire(document.querySelector('button[aria-label="Stop and send"]')!, 'click');
	await settle();
};

describe('spawn prompt dictation', () => {
	it('renders no mic without speech-to-text, even with text-to-speech on', () => {
		render({ stt: false, tts: true });
		expect(mic()).toBeNull();
		expect(document.querySelector('[data-journey="spawn-dictation"]')).toBeNull();
	});

	it('renders the shared mic without a voice-mode toggle when STT is on', () => {
		render({ stt: true, tts: true });
		expect(mic()).not.toBeNull();
		expect(document.querySelector('[data-journey="voice-controls"]')).not.toBeNull();
		expect(document.querySelector('button[aria-label="More voice options"]')).toBeNull();
	});

	it('records inside the prompt tools rather than in a floating panel', async () => {
		render({ stt: true, tts: false });
		await tap();
		const host = document.querySelector('[data-journey="spawn-dictation"]') as HTMLElement;
		const bar = host.querySelector<HTMLElement>('[data-journey="voice-recording"]');
		expect(bar?.dataset.phase).toBe('recording');
		expect(host.classList.contains('active')).toBe(true);
		expect(bar?.querySelector('button[aria-label="Stop and send"]')).not.toBeNull();
		vi.advanceTimersByTime(GHOST_CLICK_MS);
		bar?.querySelector<HTMLButtonElement>('button[aria-label="Discard recording"]')?.click();
		await settle();
		expect(host.querySelector('[data-journey="voice-recording"]')).toBeNull();
		expect(mic()).not.toBeNull();
		expect(mic()?.dataset.mode).toBe('mic');
		expect(document.querySelector('button[aria-label="Voice modes"]')).toBeNull();
		expect(postForm).not.toHaveBeenCalled();
	});

	it('a tap keeps recording: its click lands on the bar that replaced the mic and is dropped', async () => {
		render({ stt: true, tts: false });
		fire(mic()!, 'pointerdown');
		await settle();
		const bar = () => document.querySelector<HTMLElement>('[data-journey="voice-recording"]');
		const discard = bar()!.querySelector<HTMLButtonElement>('button[aria-label="Discard recording"]')!;
		vi.advanceTimersByTime(80);
		fire(discard, 'pointerup');
		await settle();
		fire(discard, 'click');
		await settle();
		expect(bar()?.dataset.phase).toBe('recording');
		vi.advanceTimersByTime(3000);
		fire(bar()!.querySelector('button[aria-label="Stop and send"]')!, 'click');
		await settle();
		expect(postForm).toHaveBeenCalledTimes(1);
		expect(sf.form.prompt.trim()).toBe('fix the login bug');
	});

	it('a later tap on discard still discards', async () => {
		render({ stt: true, tts: false });
		await tap();
		const discard = document.querySelector<HTMLButtonElement>('button[aria-label="Discard recording"]')!;
		fire(discard, 'pointerdown');
		fire(discard, 'pointerup');
		fire(discard, 'click');
		await settle();
		expect(document.querySelector('[data-journey="voice-recording"]')).toBeNull();
		expect(mic()).not.toBeNull();
		expect(postForm).not.toHaveBeenCalled();
	});

	it('shows only discard, the wave and confirm while recording: the mic is hidden', async () => {
		render({ stt: true, tts: false });
		await tap();
		const host = document.querySelector('[data-journey="spawn-dictation"]') as HTMLElement;
		expect(mic()).toBeNull();
		const labels = [...host.querySelectorAll('button')].map((b) => b.getAttribute('aria-label'));
		expect(labels).toEqual(['Discard recording', 'Stop and send']);
	});

	it('discards while transcribing: back to the mic, the transcript never lands', async () => {
		let reply: (v: { text: string }) => void = () => {};
		let signal: AbortSignal | undefined;
		postForm.mockImplementationOnce(
			(_p: string, _f: FormData, opts?: { signal?: AbortSignal }) =>
				new Promise<{ text: string }>((r) => {
					signal = opts?.signal;
					reply = r;
				})
		);
		voice.autoSend = true;
		render({ stt: true, tts: false });
		await dictate();
		const bar = () => document.querySelector<HTMLElement>('[data-journey="voice-recording"]');
		expect(bar()?.dataset.phase).toBe('transcribing');
		expect(mic()).toBeNull();
		const discard = bar()!.querySelector<HTMLButtonElement>('button[aria-label="Discard recording"]')!;
		expect(discard.disabled).toBe(false);
		fire(discard, 'click');
		expect(bar()).toBeNull();
		expect(mic()).not.toBeNull();
		expect(signal?.aborted).toBe(true);
		reply({ text: 'too late' });
		await settle();
		expect(sf.form.prompt).toBe('');
		expect(sf.submit).not.toHaveBeenCalled();
	});

	it('never submits after the dialog closes mid-transcription with auto-send on', async () => {
		let reply: (v: { text: string }) => void = () => {};
		postForm.mockImplementationOnce(() => new Promise<{ text: string }>((r) => (reply = r)));
		voice.autoSend = true;
		render({ stt: true, tts: false });
		await dictate();
		expect(document.querySelector<HTMLElement>('[data-journey="voice-recording"]')?.dataset.phase).toBe(
			'transcribing'
		);
		unmount(comp!);
		comp = null;
		reply({ text: 'spawn this anyway' });
		await settle();
		expect(sf.submit).not.toHaveBeenCalled();
		expect(sf.form.prompt).toBe('');
	});

	it('lands the dictated transcript in the prompt', async () => {
		render({ stt: true, tts: false });
		sf.form.prompt = 'context';
		await dictate();
		expect(postForm).toHaveBeenCalledTimes(1);
		expect(sf.form.prompt.trim()).toBe('context\n\nfix the login bug');
		expect(sf.submit).not.toHaveBeenCalled();
	});

	it('submits the transcript as the session prompt with auto-send on', async () => {
		voice.autoSend = true;
		render({ stt: true, tts: false });
		await dictate();
		expect(sf.submit).toHaveBeenCalledTimes(1);
		expect(submitted).toEqual(['fix the login bug']);
	});
});
