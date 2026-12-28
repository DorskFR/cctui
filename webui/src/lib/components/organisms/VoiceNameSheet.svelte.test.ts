// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { VoiceOverride } from '@bindings/VoiceOverride';
import { settings } from '#lib/settings.svelte.ts';
import type { LiveSession } from '#lib/voice/liveSession.svelte.ts';
import { sessionVoices } from '#lib/voice/sessionVoices.svelte.ts';
import VoiceNameSheet from './VoiceNameSheet.svelte';

const { put } = vi.hoisted(() => ({ put: vi.fn(async (_id: string, _over: VoiceOverride) => {}) }));
vi.mock('@tanstack/svelte-query', async (real) => {
	const kit = await real<typeof import('@tanstack/svelte-query')>();
	const client = new kit.QueryClient();
	return { ...kit, useQueryClient: () => client };
});
vi.mock('#lib/queries/index.ts', () => ({
	endpoints: { voiceVoices: async () => ({ voices: ['heart', 'alfie', 'juno'] }), putSessionVoice: put },
	qk: { sessionsAll: ['sessions'] },
	useVoiceConfig: () => ({ data: { stt: true, tts: true, tts_voice: 'heart', tts_model: 'x' } })
}));

const row = (id: string, voice_override?: VoiceOverride) =>
	({ id, machine_id: 'm', working_dir: '/w', voice_override }) as SessionListItem;
let comp: ReturnType<typeof mount> | undefined;
const start = vi.fn();
const selects = () => [...document.querySelectorAll('select')] as HTMLSelectElement[];
const shown = () => selects().map((s) => s.value);
const source = () => document.querySelector('.source')?.textContent ?? null;
const choose = (n: number, value: string) => {
	selects()[n].value = value;
	selects()[n].dispatchEvent(new Event('change', { bubbles: true }));
	flushSync();
};
async function open(id = 'a') {
	const session = { naming: null, start } as unknown as LiveSession;
	comp = mount(VoiceNameSheet, {
		target: document.body,
		props: { session, id, title: 'Overlord' }
	});
	await new Promise((r) => setTimeout(r));
	flushSync();
}
const talk = async () => {
	document.querySelector('form')?.dispatchEvent(new SubmitEvent('submit', { cancelable: true, bubbles: true }));
	await new Promise((r) => setTimeout(r));
	flushSync();
};

beforeEach(() => {
	localStorage.clear();
	put.mockReset();
	put.mockImplementation(async (id, over) => {
		const set = over.voice || over.speed ? over : undefined;
		sessionVoices.open = sessionVoices.open.map((s) => (s.id === id ? row(id, set) : s));
	});
	start.mockClear();
	settings.setVoice({ voice: '', speed: 1, sessions: [], folders: {} });
	sessionVoices.open = [row('a', { voice: 'alfie', speed: 1.25 }), row('new')];
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = undefined;
	document.body.innerHTML = '';
});

describe('the sheet that starts voice', () => {
	it('opens with what the session will speak with, and says so', async () => {
		await open();
		expect(shown()).toEqual(['alfie', '1.25']);
		expect(source()).toBe('Last used in this session');
	});

	it('the default picked is what is saved and spoken', async () => {
		await open();
		choose(0, '');
		choose(1, '');
		expect(source()).toBeNull();
		await talk();
		expect(put).toHaveBeenCalledWith('a', { voice: null, speed: null });
		expect(settings.voice.sessions).toEqual([expect.not.objectContaining({ voice: expect.anything() })]);
		expect(start).toHaveBeenCalled();
	});

	it('a new session opens with the last pick of its folder', async () => {
		settings.setVoice({ folders: { 'm:/w': { voice: 'juno', speed: 1.5 } } });
		await open('new');
		expect(shown()).toEqual(['juno', '1.5']);
		expect(source()).toBe('Last used in this folder');
		await talk();
		expect(put).toHaveBeenCalledWith('new', { voice: 'juno', speed: 1.5 });
		expect(sessionVoices.resolve('new')).toEqual({ voice: 'juno', speed: 1.5, from: 'session' });
	});

	it('takes a free voice where the folder voice is already talking, and does not remember it', async () => {
		const folders = { 'm:/w': { voice: 'alfie', speed: 1.25 } };
		settings.setVoice({ sessions: [{ id: 'a', name: 'Boss', color: 0 }], folders });
		await open('new');
		expect(shown()).toEqual(['juno', '1.25']);
		expect(source()).toBe('Sounds different from the others you talk with');
		await talk();
		expect(put).toHaveBeenCalledWith('new', { voice: 'juno', speed: 1.25 });
		expect(settings.voice.folders).toEqual(folders);
	});

	it('keeps the default picked beside another session', async () => {
		settings.setVoice({ sessions: [{ id: 'a', name: 'Boss', color: 0 }] });
		await open('new');
		choose(0, '');
		await talk();
		expect(put).not.toHaveBeenCalled();
		expect(sessionVoices.resolve('new').from).toBe('default');
	});
});
