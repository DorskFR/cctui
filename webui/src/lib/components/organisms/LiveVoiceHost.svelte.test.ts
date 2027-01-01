// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { settings } from '#lib/settings.svelte.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { liveSession } from '#lib/voice/liveSession.svelte.ts';
import LiveVoiceHost from './LiveVoiceHost.svelte';

const { config, signOut, calls, endVoiceCall } = vi.hoisted(() => ({
	calls: { on: [] as { own: boolean; session_id: string; conversation: string }[] },
	endVoiceCall: vi.fn(async (_: { conversation: string }) => {}),
	config: { data: undefined as { stt: boolean; tts: boolean; tts_voice?: string } | undefined, bump: () => {} },
	signOut: { run: () => {} }
}));
vi.mock('@tanstack/svelte-query', async (real) => {
	const kit = await real<typeof import('@tanstack/svelte-query')>();
	const client = new kit.QueryClient();
	return { ...kit, useQueryClient: () => client };
});
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('#lib/auth.svelte.ts', () => ({
	auth: {
		onForget: () => () => {},
		onSignOut: (fn: () => void) => {
			signOut.run = fn;
			return () => {};
		}
	}
}));
vi.mock('#lib/queries/index.ts', async () => {
	const { createSubscriber } = await import('svelte/reactivity');
	const read = createSubscriber((update) => {
		config.bump = update;
	});
	return {
		endpoints: { voiceVoices: async () => ({ voices: [] }), voiceCalls: async () => ({ calls: calls.on }), endVoiceCall },
		qk: { voiceCalls: ['voice-calls'] },
		useAccounts: () => ({ data: [] }),
		useVoiceCalls: () => ({ data: [] }),
		useVoiceConfig: () => ({
			get data() {
				read();
				return config.data;
			}
		})
	};
});

let comp: ReturnType<typeof mount>;
const bubbles = () =>
	[...document.querySelectorAll<HTMLElement>('[data-journey="voice-bubbles"] [data-session]')].map((b) => b.dataset.session);
const answer = (data: typeof config.data) => {
	config.data = data;
	config.bump();
	flushSync();
};

beforeEach(() => {
	config.data = undefined;
	settings.setVoice({
		sessions: [
			{ id: 'a', name: 'Work', color: 0 },
			{ id: 'b', name: 'Home', color: 1 }
		]
	});
	Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, get: () => 600 });
	comp = mount(LiveVoiceHost, {
		target: document.body,
		props: { signedIn: true }
	});
	flushSync();
	liveSession.sessionId = 'a';
	liveSession.sessionName = 'Alpha';
	liveSession.voice.status = 'listening';
	flushSync();
});
afterEach(() => {
	liveSession.end();
	unmount(comp);
	document.body.innerHTML = '';
});

describe('LiveVoiceHost', () => {
	it('shows a bubble for each session one talks with, on every page, with voice on or off', () => {
		liveSession.end();
		flushSync();
		expect(bubbles()).toEqual([]);
		answer({ stt: true, tts: true });
		expect(bubbles()).toEqual(['a', 'b']);
		liveSession.end();
		flushSync();
		expect(bubbles()).toEqual(['a', 'b']);
		liveSession.leave('b');
		flushSync();
		expect(bubbles()).toEqual(['a']);
	});

	it.each([
		["the user's voice", 'juno', 0.75],
		["the instance's voice", '', 2],
		['a voice without a speed', 'ryan', 1.25]
	])('turns the speed saved for %s into the speed of all, once', (_, voice, speed) => {
		const speeds = { juno: 0.75, harper: 2 };
		settings.setVoice({ voice, speed: 1.25, speeds });
		flushSync();
		expect(settings.voice.speeds, 'the default voice is not known yet').toEqual(speeds);
		answer({ stt: true, tts: true, tts_voice: 'harper' });
		expect(settings.voice.speed).toBe(speed);
		expect(settings.voice).not.toHaveProperty('speeds');
		settings.setVoice({ voice: 'harper' });
		flushSync();
		expect(settings.voice.speed).toBe(speed);
		settings.setVoice({ voice: '', speed: 1 });
	});

	it('asks for a short name before a session is taken into voice', () => {
		answer({ stt: true, tts: true });
		liveSession.naming = { id: 'c', title: 'Gamma' };
		flushSync();
		expect(document.querySelector('#voice-name input')).not.toBeNull();
		expect(liveSession.sessionId).toBe('a');
	});

	it('ends voice when the server says it has none, not while it has no answer', () => {
		answer({ stt: true, tts: true });
		answer(undefined);
		expect(liveSession.active).toBe(true);
		answer({ stt: true, tts: false });
		expect(liveSession.active).toBe(false);
	});

	it('puts the mute in the header of the sheet on top, and takes it away with voice or the sheet', async () => {
		const sheet = (kind: string, head: string) => {
			const d = document.createElement('dialog');
			d.dataset.tsu = kind;
			d.innerHTML = `<div class="${head}"><span>Title</span><button>Close</button></div>`;
			d.setAttribute('open', '');
			document.body.append(d);
			return d;
		};
		const mute = (d: Element) => d.querySelector('[data-journey="voice-modal-mute"]');
		const settled = async () => {
			await new Promise((r) => setTimeout(r));
			flushSync();
		};
		const below = sheet('Drawer', 'nc-head');
		await settled();
		expect(mute(below)?.nextElementSibling?.textContent).toBe('Close');
		const top = sheet('Modal', 'sheet-head');
		await settled();
		expect([!!mute(below), !!mute(top)]).toEqual([false, true]);
		top.removeAttribute('open');
		await settled();
		expect([!!mute(below), !!mute(top)]).toEqual([true, false]);
		liveSession.end();
		await settled();
		expect(document.querySelector('[data-journey="voice-modal-mute"]')).toBeNull();
	});

	it('ends voice on sign-out', () => {
		signOut.run();
		expect(liveSession.active).toBe(false);
	});
});

it('shows the call that runs here though another device took it out of voice', () => {
	answer({ stt: true, tts: true });
	settings.setVoice({ sessions: [{ id: 'b', name: 'Home', color: 1 }] });
	flushSync();
	expect(bubbles()).toEqual(['b', 'a']);
	settings.setVoice({ sessions: [] });
	flushSync();
	expect(bubbles()).toEqual(['a']);
	expect(document.querySelector('[data-session="a"] button')?.getAttribute('aria-label')).toContain('Work');
	liveSession.leave('a');
	flushSync();
	expect(bubbles()).toEqual([]);
	expect(liveSession.active).toBe(false);
});

it('ends the call of a session taken out of voice on whichever device it runs, and no other', async () => {
	endVoiceCall.mockClear();
	const other = { own: false, session_id: 'b', conversation: 'of-another-user' };
	calls.on = [other, { own: true, session_id: 'c', conversation: 'with-another' }];
	liveSession.leave('b');
	await new Promise((r) => setTimeout(r));
	expect(endVoiceCall).not.toHaveBeenCalled();
	liveSession.end();
	calls.on = [other, { own: true, session_id: 'a', conversation: 'phone' }];
	liveSession.leave('a');
	await vi.waitFor(() => expect(endVoiceCall).toHaveBeenCalledTimes(1));
	expect(endVoiceCall.mock.calls[0][0]).toMatchObject({ conversation: 'phone' });
});

it('takes the notice of a call ended from elsewhere away before the next one is named or begins', () => {
	answer({ stt: true, tts: true });
	const notices = () => toasts.items.filter((t) => t.message.startsWith('Call ended from')).length;
	for (const begins of [
		() => (liveSession.naming = { id: 'c', title: 'Gamma' }),
		() => (liveSession.voice.status = 'listening')
	]) {
		liveSession.end();
		flushSync();
		liveSession.onEndedFrom?.('Firefox · macOS');
		flushSync();
		expect(notices()).toBe(1);
		begins();
		flushSync();
		expect(notices()).toBe(0);
		liveSession.naming = null;
	}
});
