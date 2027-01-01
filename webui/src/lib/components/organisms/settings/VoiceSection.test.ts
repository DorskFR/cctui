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
const LIVE_ROWS = ['When you mute or unmute', 'Interrupt by talking', 'Talk for at least', 'How loud', 'Stop words', 'Wait before replying', 'Spoken reply style'];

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

	const slider = (label: string) => document.querySelector<HTMLInputElement>(`input[type="range"][aria-label="${label}"]`)!;
	const besides = (el: HTMLElement) => el.closest('[data-setting-row]')?.querySelector('output')?.textContent;

	it('picks seconds on a slider, and saves where the finger lets go', () => {
		render(true, true);
		for (const [label, min, max, step, key] of [
			['Talk for at least', '100', '2000', '100', 'bargeInMs'],
			['Wait before replying', '0', '5000', '250', 'replyDelayMs'],
			['End of turn after', '500', '6000', '250', 'endOfTurnMs']
		] as const) {
			const el = slider(label);
			expect([el.min, el.max, el.step], label).toEqual([min, max, step]);
			const before = settings.voice[key];
			el.value = '1500';
			el.dispatchEvent(new Event('input', { bubbles: true }));
			flushSync();
			expect(besides(el), 'the number follows').toBe('1.5 s');
			expect(settings.voice[key], 'nothing is saved yet').toBe(before);
			el.dispatchEvent(new Event('change', { bubbles: true }));
			flushSync();
			expect(settings.voice[key]).toBe(1500);
			settings.setVoice({ [key]: before });
			flushSync();
			expect(besides(el)).toBe(`${before / 1000} s`);
		}
	});

	it('shows how long and how loud to talk at any time, to be set while interrupting is on', () => {
		settings.setVoice({ bargeIn: false });
		render(true, true);
		const levels = () => [...document.querySelectorAll<HTMLElement>('[role="radiogroup"][aria-label="How loud"] [role="radio"]')];
		expect(levels().map((o) => o.textContent?.trim())).toEqual(['Any voice', 'Normal', 'Louder']);
		expect(slider('Talk for at least').disabled).toBe(true);
		levels()[0].click();
		flushSync();
		expect(settings.voice.bargeInLevel).toBe('normal');
		settings.setVoice({ bargeIn: true });
		flushSync();
		expect(slider('Talk for at least').disabled).toBe(false);
		levels()[0].click();
		flushSync();
		expect(settings.voice.bargeInLevel).toBe('any');
		settings.setVoice({ bargeIn: false, bargeInLevel: 'normal' });
	});

	it('says "muted" unless it is to sound or to be silent', () => {
		render(true, true);
		const cues = () => [...document.querySelectorAll<HTMLElement>('[role="radiogroup"][aria-label="When you mute or unmute"] [role="radio"]')];
		expect(cues().map((o) => [o.textContent?.trim(), o.getAttribute('aria-checked')])).toEqual([['Say it', 'true'], ['Sound', 'false'], ['Nothing', 'false']]);
		for (const [i, muteCue] of (['say', 'sound', 'none'] as const).entries()) {
			cues()[i].click();
			flushSync();
			expect(settings.voice.muteCue).toBe(muteCue);
		}
		settings.setVoice({ muteCue: 'say' });
	});

	it('takes the stop words as a list with commas, an empty one for none', () => {
		render(true, true);
		const field = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Stop words"]')!;
		expect(field.value).toBe('stop, wait, hold on, arrête, attends');
		expect(field.disabled, 'they work with interrupting off').toBe(false);
		const type = (text: string) => {
			field.value = text;
			field.dispatchEvent(new Event('change', { bubbles: true }));
			flushSync();
		};
		type('basta,, Stop 、ストップ,');
		expect(settings.voice.stopWords).toEqual(['basta', 'Stop', 'ストップ']);
		expect(field.value).toBe('basta, Stop, ストップ');
		type('  ');
		expect(settings.voice.stopWords).toEqual([]);
		settings.setVoice({ stopWords: undefined as never });
		flushSync();
		expect(settings.voice.stopWords).toHaveLength(5);
	});

	it('shows the voice-mode rows with both halves on', () => {
		const text = render(true, true);
		for (const row of [...STT_ROWS, ...TTS_ROWS, ...LIVE_ROWS]) expect(text, row).toContain(row);
	});
});
