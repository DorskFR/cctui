// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

const query = vi.hoisted(() => ({ data: undefined as Record<string, unknown> | undefined }));
const voiceVoices = vi.hoisted(() => vi.fn(async () => ({ voices: ['af_heart'] })));
vi.mock('#lib/queries/index.ts', () => ({ useVoiceConfig: () => query, endpoints: { voiceVoices } }));
const phone = vi.hoisted(() => ({ is: false }));
vi.mock('#lib/voice/devices.ts', () => ({
	canPickSpeaker: () => !phone.is,
	micBindsSpeaker: () => phone.is,
	listDevices: async () => []
}));

import VoiceSection from './VoiceSection.svelte';
import { settings } from '#lib/settings.svelte.ts';
import { echo, ECHO_KEY } from '#lib/voice/echo.svelte.ts';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	vi.clearAllMocks();
});

function render(stt: boolean, tts: boolean) {
	query.data = {
		enabled: stt || tts,
		stt,
		tts,
		stt_model: stt ? 'parakeet' : '',
		stt_language: null,
		tts_model: tts ? 'kokoro' : '',
		tts_voice: 'af_heart',
		tts_format: 'opus',
		can_summarize: false
	};
	comp = mount(VoiceSection, { target: document.body });
	flushSync();
	return document.body.textContent ?? '';
}

const STT_ROWS = ['Microphone', 'Send dictation automatically'];
const TTS_ROWS = ['Auto-play voice notes', 'Speaker', 'Playback speed'];
const LIVE_ROWS = ['Interrupt by talking', 'Wait before replying', 'Spoken reply style'];

describe('VoiceSection follows the speech capabilities', () => {
	it('renders nothing without a speech service', () => {
		expect(render(false, false).trim()).toBe('');
		expect(voiceVoices).not.toHaveBeenCalled();
	});

	it('hides the speech-to-text rows when STT is off', () => {
		const text = render(false, true);
		for (const row of STT_ROWS) expect(text, row).not.toContain(row);
		for (const row of LIVE_ROWS) expect(text, row).not.toContain(row);
		for (const row of TTS_ROWS) expect(text, row).toContain(row);
	});

	it('hides the text-to-speech rows when TTS is off', () => {
		const text = render(true, false);
		for (const row of TTS_ROWS) expect(text, row).not.toContain(row);
		for (const row of LIVE_ROWS) expect(text, row).not.toContain(row);
		for (const row of STT_ROWS) expect(text, row).toContain(row);
		expect(voiceVoices).not.toHaveBeenCalled();
	});

	it('offers a phone its headphones instead of a list of speakers', () => {
		phone.is = true;
		render(true, true);
		expect(document.querySelector('select[aria-label="Speaker"]')).toBeNull();
		[...document.querySelectorAll<HTMLElement>('[role="radio"]')].find((o) => o.textContent?.trim() === 'Headphones')!.click();
		flushSync();
		expect(settings.voice).toMatchObject({ phoneHeadphones: true });
		expect(settings.voice.speakerId).toBeUndefined();
		settings.setVoice({ phoneHeadphones: false });
		phone.is = false;
	});

	it('has one switch for echo cancelling, on until it is turned off', () => {
		render(true, true);
		const cancel = () => document.querySelector<HTMLElement>('[role="switch"][aria-label="Echo cancelling"], input[aria-label="Echo cancelling"]')!;
		expect(echo.wanted).toBe(true);
		cancel().click();
		flushSync();
		expect(echo.wanted).toBe(false);
		expect(localStorage.getItem(ECHO_KEY)).toBe('off');
		cancel().click();
		flushSync();
		expect(echo.on).toBe(true);
	});

	it('marks a saved voice the model lacks and names the voice used instead', async () => {
		voiceVoices.mockResolvedValue({ voices: ['harper', 'ryan'] });
		settings.setVoice({ voice: 'af_heart' });
		query.data = {
			enabled: true,
			stt: false,
			tts: true,
			stt_model: '',
			stt_language: null,
			tts_model: 'phonon-en',
			tts_voice: 'harper',
			tts_format: 'opus',
			can_summarize: false
		};
		comp = mount(VoiceSection, { target: document.body });
		await vi.waitFor(() => expect(voiceVoices).toHaveBeenCalled());
		await Promise.resolve();
		flushSync();
		const voice = document.querySelector<HTMLSelectElement>('select[aria-label="Voice"]');
		const options = [...(voice?.options ?? [])].map((o) => [o.value, o.textContent?.trim()]);
		expect(options).toEqual([
			['', 'Instance default'],
			['af_heart', 'af_heart: not available on phonon-en, using harper'],
			['harper', 'harper'],
			['ryan', 'ryan']
		]);
		settings.setVoice({ voice: '' });
	});

	it('names the model\'s first voice when the instance voice is stale too', async () => {
		voiceVoices.mockResolvedValue({ voices: ['harper', 'ryan'] });
		settings.setVoice({ voice: 'bf_emma' });
		query.data = {
			enabled: true,
			stt: false,
			tts: true,
			stt_model: '',
			stt_language: null,
			tts_model: 'phonon-en',
			tts_voice: 'af_heart',
			tts_format: 'opus',
			can_summarize: false
		};
		comp = mount(VoiceSection, { target: document.body });
		await vi.waitFor(() => expect(voiceVoices).toHaveBeenCalled());
		await Promise.resolve();
		flushSync();
		const voice = document.querySelector<HTMLSelectElement>('select[aria-label="Voice"]');
		const stale = [...(voice?.options ?? [])].find((o) => o.value === 'bf_emma');
		expect(stale?.textContent?.trim()).toBe('bf_emma: not available on phonon-en, using harper');
		settings.setVoice({ voice: '' });
	});

	it('shows the voice-mode rows with both halves on', () => {
		const text = render(true, true);
		for (const row of [...STT_ROWS, ...TTS_ROWS, ...LIVE_ROWS]) expect(text, row).toContain(row);
	});
});
