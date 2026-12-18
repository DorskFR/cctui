// @vitest-environment happy-dom
import { flushSync, mount, unmount, tick } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { SpeechSettingsInfo } from '@bindings/SpeechSettingsInfo';
import { ApiError } from '#lib/api.ts';

const api = vi.hoisted(() => ({
	speechSettings: vi.fn(),
	setSpeechSettings: vi.fn(),
	speechCatalog: vi.fn(),
	testSpeech: vi.fn()
}));
const toast = vi.hoisted(() => ({ ok: vi.fn(), error: vi.fn() }));
vi.mock('#lib/queries/index.ts', () => ({ endpoints: api }));
vi.mock('#lib/toast.svelte.ts', () => ({ toasts: toast }));

import SpeechGroup from './SpeechGroup.svelte';
import { serverSave } from './serverSave.svelte.ts';

let comp: ReturnType<typeof mount> | null = null;
beforeEach(() => {
	vi.useFakeTimers();
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.replaceChildren();
	vi.useRealTimers();
	vi.clearAllMocks();
});

const settle = async () => {
	for (let i = 0; i < 5; i++) await tick();
	flushSync();
};
/** Lets the auto-save pause run out and the write land. */
const pause = async () => {
	await vi.advanceTimersByTimeAsync(700);
	await settle();
};
const button = (text: string) =>
	[...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === text) as
		| HTMLButtonElement
		| undefined;
const input = (label: string) =>
	document.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`) as HTMLInputElement;
const select = (label: string) =>
	document.querySelector<HTMLSelectElement>(`select[aria-label="${label}"]`) as HTMLSelectElement;
const optionsOf = (label: string) => [...select(label).options].map((o) => o.value);
const choose = (label: string, value: string) => {
	const el = select(label);
	el.value = value;
	el.dispatchEvent(new Event('change', { bubbles: true }));
	flushSync();
};
const type = (el: HTMLInputElement, value: string) => {
	el.value = value;
	el.dispatchEvent(new Event('input', { bubbles: true }));
	flushSync();
};

const config = {
	enabled: true,
	base_url: 'http://speech-router.ai:8000/v1',
	stt_model: 'parakeet',
	stt_language: null,
	stt_part_ms: null,
	tts_model: 'kokoro',
	tts_voice: 'af_heart',
	tts_format: 'opus',
	summary_model: ''
};
const catalog = {
	models: ['parakeet', 'whistle', 'kokoro', 'qwen3-1.7b'],
	stt_models: ['parakeet', 'whistle'],
	tts_models: ['kokoro'],
	text_models: ['qwen3-1.7b'],
	voices: ['af_heart', 'bf_emma']
};
const info = (over: Partial<SpeechSettingsInfo> = {}): SpeechSettingsInfo => ({
	config,
	has_key: false,
	source: 'settings',
	revision: 'r1',
	...over
});

describe('speech settings', () => {
	it('sends a new key write-only, keeps it otherwise, and clears it explicitly', async () => {
		api.speechSettings.mockResolvedValue(info());
		api.speechCatalog.mockResolvedValue(catalog);
		comp = mount(SpeechGroup, { target: document.body });
		await settle();
		expect(document.body.textContent).toContain('no key');
		expect(input('Base URL').value).toBe(config.base_url);
		expect(button('Save')).toBeUndefined();

		api.setSpeechSettings.mockResolvedValue(info({ has_key: true }));
		type(input('API key'), ' sk-new ');
		await pause();
		expect(api.setSpeechSettings).not.toHaveBeenCalled();
		input('API key').dispatchEvent(new FocusEvent('blur'));
		await settle();
		expect(api.setSpeechSettings).toHaveBeenCalledWith({ config, revision: 'r1', api_key: 'sk-new' });
		expect(document.body.textContent).toContain('key set');
		expect(input('API key').value).toBe('');

		api.setSpeechSettings.mockResolvedValue(info({ has_key: true, config: { ...config, tts_voice: 'bf_emma' } }));
		choose('Voice', 'bf_emma');
		await pause();
		expect(api.setSpeechSettings).toHaveBeenLastCalledWith({
			config: { ...config, tts_voice: 'bf_emma' },
			revision: 'r1'
		});

		api.setSpeechSettings.mockResolvedValue(info());
		button('Clear key')?.click();
		await settle();
		expect(api.setSpeechSettings).toHaveBeenLastCalledWith(
			expect.objectContaining({ clear_key: true })
		);
		expect(document.body.textContent).toContain('no key');
	});

	it('offers each picker the catalog models of its role and plays the test sample', async () => {
		api.speechSettings.mockResolvedValue(info({ config: { ...config, tts_voice: 'bf_emma' } }));
		api.speechCatalog.mockResolvedValue(catalog);
		api.testSpeech.mockResolvedValue(new Blob([new Uint8Array([1, 2])], { type: 'audio/ogg' }));
		const play = vi.fn().mockResolvedValue(undefined);
		vi.stubGlobal(
			'Audio',
			vi.fn(function (this: { play: typeof play }) {
				this.play = play;
			})
		);
		comp = mount(SpeechGroup, { target: document.body });
		await settle();

		expect(optionsOf('Speech-to-text model')).toEqual(['', 'parakeet', 'whistle']);
		expect(optionsOf('Text-to-speech model')).toEqual(['', 'kokoro']);
		expect(optionsOf('Voice')).toEqual(['af_heart', 'bf_emma']);
		expect(optionsOf('Summary model')).toEqual(['', 'qwen3-1.7b']);

		api.setSpeechSettings.mockResolvedValue(info());
		choose('Speech-to-text model', 'whistle');
		choose('Summary model', 'qwen3-1.7b');
		await pause();
		expect(api.setSpeechSettings).toHaveBeenLastCalledWith({
			config: { ...config, tts_voice: 'bf_emma', stt_model: 'whistle', summary_model: 'qwen3-1.7b' },
			revision: 'r1'
		});

		button('Test')?.click();
		await settle();
		expect(play).toHaveBeenCalled();
		expect(toast.ok).toHaveBeenCalledWith('Speech service is working');
		vi.unstubAllGlobals();
	});

	it('lists the voices of the picked text-to-speech model and replaces a voice it lacks', async () => {
		const both = { ...catalog, tts_models: ['kokoro', 'phonon-en'] };
		const phonon = { ...both, voices: ['harper', 'ryan'] };
		let answerPhonon: () => void = () => {};
		api.speechSettings.mockResolvedValue(info());
		api.speechCatalog.mockImplementation((model?: string) =>
			model === 'phonon-en'
				? new Promise((resolve) => (answerPhonon = () => resolve(phonon)))
				: Promise.resolve(both)
		);
		comp = mount(SpeechGroup, { target: document.body });
		await settle();
		expect(api.speechCatalog).toHaveBeenLastCalledWith('kokoro');
		expect(optionsOf('Voice')).toEqual(['af_heart', 'bf_emma']);

		const saved = { ...config, tts_model: 'phonon-en', tts_voice: 'harper' };
		api.setSpeechSettings.mockResolvedValue(info({ config: saved }));
		choose('Text-to-speech model', 'phonon-en');
		await pause();
		expect(api.speechCatalog).toHaveBeenLastCalledWith('phonon-en');
		expect(api.setSpeechSettings).not.toHaveBeenCalled();

		answerPhonon();
		await settle();
		expect(optionsOf('Voice')).toEqual(['harper', 'ryan']);
		expect(select('Voice').value).toBe('harper');
		await pause();
		expect(api.setSpeechSettings).toHaveBeenCalledTimes(1);
		expect(api.setSpeechSettings).toHaveBeenLastCalledWith({ config: saved, revision: 'r1' });
	});

	it('falls back to every model when the service tags none', async () => {
		api.speechSettings.mockResolvedValue(info());
		api.speechCatalog.mockResolvedValue({
			...catalog,
			stt_models: [],
			tts_models: [],
			text_models: []
		});
		comp = mount(SpeechGroup, { target: document.body });
		await settle();
		expect(optionsOf('Speech-to-text model')).toEqual(['', ...catalog.models]);
	});

	it('turns speech-to-text and text-to-speech off separately, each behind a confirmation', async () => {
		api.speechSettings.mockResolvedValue(info());
		api.speechCatalog.mockResolvedValue(catalog);
		comp = mount(SpeechGroup, { target: document.body });
		await settle();

		api.setSpeechSettings.mockResolvedValue(info({ config: { ...config, stt_model: '' } }));
		choose('Speech-to-text model', '');
		await pause();
		expect(api.setSpeechSettings).not.toHaveBeenCalled();
		button('Save anyway')?.click();
		await settle();
		expect(api.setSpeechSettings).toHaveBeenLastCalledWith({
			config: { ...config, stt_model: '' },
			revision: 'r1'
		});

		api.setSpeechSettings.mockResolvedValue(info({ config: { ...config, tts_model: '' } }));
		choose('Speech-to-text model', 'parakeet');
		choose('Text-to-speech model', '');
		await pause();
		expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain(
			'This save removes these for every user: read-aloud.'
		);
		button('Save anyway')?.click();
		await settle();
		expect(api.setSpeechSettings).toHaveBeenLastCalledWith({
			config: { ...config, tts_model: '' },
			revision: 'r1'
		});
	});

	it('names the controls a blank model removes and cancelling saves nothing', async () => {
		api.speechSettings.mockResolvedValue(info());
		api.speechCatalog.mockResolvedValue(catalog);
		comp = mount(SpeechGroup, { target: document.body });
		await settle();
		expect(select('Speech-to-text model').options[0].textContent?.trim()).toBe(
			'Off (disables dictation)'
		);
		expect(select('Text-to-speech model').options[0].textContent?.trim()).toBe(
			'Off (disables read-aloud)'
		);
		expect(select('Summary model').options[0].textContent?.trim()).toBe('Off');

		choose('Speech-to-text model', '');
		await pause();
		expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain(
			'This save removes these for every user: the mic (dictation), voice-to-spawn, voice mode.'
		);
		button('Cancel')?.click();
		await settle();
		expect(document.querySelector('[role="alertdialog"]')).toBeNull();
		expect(select('Speech-to-text model').value).toBe('parakeet');
		await pause();
		expect(api.setSpeechSettings).not.toHaveBeenCalled();
	});

	it('reloads instead of overwriting when another tab saved first', async () => {
		api.speechSettings
			.mockResolvedValueOnce(info())
			.mockResolvedValueOnce(info({ config: { ...config, tts_voice: 'bf_emma' }, revision: 'r2' }));
		api.speechCatalog.mockResolvedValue(catalog);
		api.setSpeechSettings.mockRejectedValueOnce(new ApiError(409, 'changed elsewhere'));
		comp = mount(SpeechGroup, { target: document.body });
		await settle();

		type(input('Base URL'), 'http://other.ai:8000/v1');
		await pause();
		expect(api.setSpeechSettings).toHaveBeenLastCalledWith(expect.objectContaining({ revision: 'r1' }));
		expect(serverSave.error).toBe(
			'Speech settings were changed elsewhere. The form now shows the saved values; make your change again.'
		);
		expect(toast.ok).not.toHaveBeenCalled();
		expect(select('Voice').value).toBe('bf_emma');
		expect(input('Base URL').value).toBe(config.base_url);

		api.setSpeechSettings.mockResolvedValue(info({ revision: 'r3' }));
		choose('Voice', 'af_heart');
		await pause();
		expect(api.setSpeechSettings).toHaveBeenLastCalledWith(expect.objectContaining({ revision: 'r2' }));
	});

	it('tells the admin which voice controls are hidden while speech is on', async () => {
		api.speechSettings.mockResolvedValue(info({ config: { ...config, stt_model: '' } }));
		api.speechCatalog.mockResolvedValue(catalog);
		comp = mount(SpeechGroup, { target: document.body });
		await settle();
		expect(document.querySelector('[data-testid="speech-hint-stt"]')?.textContent).toContain(
			'the mic, voice-to-spawn and voice mode are hidden for every user'
		);
		expect(document.querySelector('[data-testid="speech-hint-tts"]')).toBeNull();
	});

	it('edits the part length in seconds and saves blank as the default', async () => {
		api.speechSettings.mockResolvedValue(info({ config: { ...config, stt_part_ms: 5000 } }));
		api.speechCatalog.mockResolvedValue(catalog);
		comp = mount(SpeechGroup, { target: document.body });
		await settle();
		const field = input('Text appears after (seconds of speech)');
		expect(field.value).toBe('5');

		api.setSpeechSettings.mockResolvedValue(info({ config: { ...config, stt_part_ms: 1500 } }));
		type(field, '1.5');
		await pause();
		expect(api.setSpeechSettings).toHaveBeenLastCalledWith({
			config: { ...config, stt_part_ms: 1500 },
			revision: 'r1'
		});

		api.setSpeechSettings.mockResolvedValue(info());
		type(input('Text appears after (seconds of speech)'), '');
		await pause();
		expect(api.setSpeechSettings).toHaveBeenLastCalledWith({ config, revision: 'r1' });
	});

	it('surfaces a save error in the page indicator', async () => {
		api.speechSettings.mockResolvedValue(info());
		api.speechCatalog.mockResolvedValue(catalog);
		api.setSpeechSettings.mockRejectedValue(new ApiError(422, 'base_url is required to enable speech'));
		comp = mount(SpeechGroup, { target: document.body });
		await settle();
		type(input('Base URL'), '');
		await pause();
		button('Save anyway')?.click();
		await settle();
		expect(serverSave.status).toBe('error');
		expect(serverSave.error).toBe('base_url is required to enable speech');
	});
});
