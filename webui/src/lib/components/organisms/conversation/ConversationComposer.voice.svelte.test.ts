// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { ScrollController } from './scroll.svelte';
import ConversationComposer from './ConversationComposer.svelte';
import type { LiveStatus, LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
import { settings } from '#lib/settings.svelte.ts';

const { postForm } = vi.hoisted(() => ({ postForm: vi.fn(async () => ({ text: 'dictated words' })) }));

vi.mock('#lib/api.ts', async (importOriginal) => {
	const real = await importOriginal<typeof import('#lib/api.ts')>();
	return { ...real, api: { ...real.api, postForm } };
});
vi.mock('#lib/queries/index.ts', async (importOriginal) => {
	const empty = () => ({ data: undefined });
	return {
		...(await importOriginal<typeof import('#lib/queries/index.ts')>()),
		useSessionAttachments: empty,
		useMachineResources: empty,
		useScheduledMessages: empty,
		useScheduledActions: () => ({}),
		useSessions: empty,
		useMe: empty,
		useVoiceConfig: empty
	};
});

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

const ID = 'aaaaaaaa-0000-0000-0000-000000000001';
let comp: ReturnType<typeof mount> | null = null;

beforeEach(() => {
	localStorage.clear();
	vi.useFakeTimers();
	vi.stubGlobal('navigator', {
		...navigator,
		mediaDevices: { getUserMedia: async () => ({ getTracks: () => [{ stop: vi.fn() }] }) }
	});
	vi.stubGlobal('MediaRecorder', FakeRecorder);
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	vi.clearAllMocks();
	vi.useRealTimers();
	vi.unstubAllGlobals();
	document.body.innerHTML = '';
});

class FakeLive {
	status = $state<LiveStatus>('off');
	level = $state(0);
	muted = $state(false);
	transcript = $state('');
	error = $state<string | null>(null);
	hearing = $state(false);
	whisper = $state(false);
	interrupt = vi.fn();
	sendNow = vi.fn();
	get active() {
		return this.status !== 'off';
	}
	toggleMute() {
		this.muted = !this.muted;
	}
}

function render(
	over: { onvoicelive?: () => void; live?: FakeLive; liveLanded?: boolean; supportsAttachments?: boolean } = {}
) {
	const props = $state({
		session: { id: ID, adapter_id: 'claude-code', status: 'active' } as SessionListItem,
		archived: false,
		lastAgentAt: null,
		supportsAttachments: over.supportsAttachments ?? false,
		scroll: { textarea: null } as unknown as ScrollController,
		onsend: vi.fn(),
		stageFiles: async () => ({ paths: [] }),
		onNewFromScript: vi.fn(),
		voiceEnabled: true,
		live: over.live as unknown as LiveVoice | undefined,
		liveLanded: over.liveLanded ?? false,
		onvoicelive: over.onvoicelive
	});
	comp = mount(ConversationComposer, { target: document.body, props });
	flushSync();
	return props;
}

function renderLive(status: LiveStatus = 'listening', over: { liveLanded?: boolean; supportsAttachments?: boolean } = {}) {
	const live = new FakeLive();
	const onvoicelive = vi.fn(() => {
		live.status = live.active ? 'off' : 'listening';
	});
	const props = render({ live, onvoicelive, ...over });
	live.status = status;
	flushSync();
	return { live, onvoicelive, props };
}

const box = () => document.querySelector('textarea') as HTMLTextAreaElement;
const type = (text: string) => {
	box().value = text;
	box().dispatchEvent(new Event('input', { bubbles: true }));
	flushSync();
};
const voiceButton = () => document.querySelector<HTMLButtonElement>('[data-journey="voice-controls"] button')!;
const sendButton = () =>
	[...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.trim() === 'Send') ??
	null;
const voiceButtons = () => [
	...document.querySelectorAll('[data-journey="composer"] [data-journey="voice-controls"] > button')
];
const arrow = () => document.querySelector<HTMLButtonElement>('button[aria-label="Voice modes"]')!;
const modeRow = (name: string) =>
	[...document.querySelectorAll<HTMLButtonElement>('[role="menuitemcheckbox"]')].find((b) =>
		b.textContent?.trim().startsWith(name)
	)!;
/** The simulated DOM has no popovers: the panel opens on the event a browser fires. */
const togglePopover = (panel: Element, newState: 'open' | 'closed') =>
	panel.dispatchEvent(Object.assign(new Event('toggle'), { newState }));
const openModes = async () => {
	togglePopover(document.querySelector('[popover][role="menu"]')!, 'open');
	await settle();
};
const pick = async (name: string) => {
	await openModes();
	modeRow(name).click();
	await settle();
};
const mic = () => document.querySelector<HTMLButtonElement>('button[aria-label^="Dictate"]')!;
const bar = () => document.querySelector<HTMLElement>('[data-journey="voice-recording"]');
const liveBar = () => document.querySelector<HTMLElement>('[data-journey="voice-live"]');
const trailing = () => [...document.querySelectorAll<HTMLButtonElement>('.ig-trailing button')];
const named = (label: string) => document.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
const tap = async (el: Element, ms = 80) => {
	fire(el, 'pointerdown');
	await settle();
	vi.advanceTimersByTime(ms);
	fire(document.body, 'pointerup');
	await settle();
};
const settle = async () => {
	for (let i = 0; i < 8; i++) await Promise.resolve();
	flushSync();
};
const fire = (el: Element, type: string) => {
	el.dispatchEvent(new Event(type, { bubbles: true, cancelable: true }));
	flushSync();
};

describe('composer: one voice button, Send always Send', () => {
	it('keeps Send in its slot with an empty draft and no second voice button', () => {
		render({ onvoicelive: vi.fn() });
		expect(sendButton()?.disabled).toBe(true);
		expect(document.querySelector('button[aria-label="Live voice"]')).toBeNull();
		expect(voiceButtons()).toEqual([voiceButton(), arrow()]);
		type('hello');
		expect(sendButton()?.disabled).toBe(false);
		type('   ');
		expect(sendButton()?.disabled).toBe(true);
	});

	it('a second tap stops and sends the dictation, with or without voice mode', async () => {
		render({ onvoicelive: vi.fn(), live: new FakeLive() });
		for (let i = 0; i < 2; i++) {
			fire(voiceButton(), 'pointerdown');
			await settle();
			vi.advanceTimersByTime(i === 0 ? 2000 : 80);
			fire(document.body, 'pointerup');
			await settle();
		}
		expect(postForm).toHaveBeenCalledTimes(1);
		expect(box().value.trim()).toBe('dictated words');
	});

	it('gives the paperclip, the mic and Send square-cornered boxes and the mic a 20px stroke glyph', () => {
		render({ onvoicelive: vi.fn(), supportsAttachments: true });
		const clip = document.querySelector<HTMLButtonElement>('[data-journey="attach"]');
		for (const b of [clip, mic()]) {
			expect(b?.classList.contains('btn-box-md')).toBe(true);
			const svg = b?.querySelector('svg');
			expect(svg?.style.fontSize).toBe('20px');
			expect(svg?.getAttribute('stroke')).toBe('currentColor');
		}
		for (const b of [clip, mic(), sendButton()]) expect(b?.classList.contains('btn-pill')).toBe(false);
		expect(clip?.textContent).not.toContain('📎');
	});

	it('the paperclip opens the file picker and stages what is picked', () => {
		render({ onvoicelive: vi.fn(), supportsAttachments: true });
		const input = document.querySelector<HTMLInputElement>('[data-journey="composer"] input[type="file"]');
		const pick = vi.fn();
		input?.addEventListener('click', pick);
		document.querySelector<HTMLButtonElement>('[data-journey="attach"]')?.click();
		expect(pick).toHaveBeenCalledTimes(1);
		expect(input?.multiple).toBe(true);
	});
});

describe('composer inline dictation', () => {
	it('records inside the composer: quit, waveform and timer, with Send in the Send slot', async () => {
		render({ onvoicelive: vi.fn() });
		await tap(mic());
		const field = document.querySelector('[data-journey="composer"] .field') as HTMLElement;
		expect(field.querySelector('[data-journey="voice-recording"]')).toBe(bar());
		expect(bar()?.dataset.phase).toBe('recording');
		expect(field.contains(voiceButton())).toBe(true);
		expect([...bar()!.querySelectorAll('button')].map((b) => b.getAttribute('aria-label'))).toEqual([
			'Discard recording'
		]);
		expect(bar()?.querySelector('.wave')).not.toBeNull();
		vi.advanceTimersByTime(4_000);
		flushSync();
		expect(bar()?.textContent).toContain('0:04');
		const send = trailing();
		expect(send.map((b) => b.textContent?.trim())).toEqual(['Send']);
		expect(send[0].classList.contains('btn-primary')).toBe(true);
		expect(send[0].disabled).toBe(false);
	});

	it('Send sends the dictation and leaves nothing to send a second time', async () => {
		const props = render({ onvoicelive: vi.fn() });
		expect(settings.voice.autoSend).toBe(false);
		await tap(mic());
		vi.advanceTimersByTime(4_000);
		fire(trailing()[0], 'click');
		await settle();
		expect(postForm).toHaveBeenCalledTimes(1);
		expect(bar()).toBeNull();
		expect(props.onsend).toHaveBeenCalledWith('dictated words', true);
		expect(box().value).toBe('');
		expect(sendButton()?.disabled).toBe(true);
	});

	it('Send keeps a typed draft out of the dictated message', async () => {
		const props = render({ onvoicelive: vi.fn() });
		type('half a thought');
		await tap(mic());
		vi.advanceTimersByTime(4_000);
		fire(trailing()[0], 'click');
		await settle();
		expect(props.onsend).toHaveBeenCalledWith('dictated words', true);
		expect(box().value).toBe('half a thought');
	});

	it('holds Send while the clip is transcribed', async () => {
		let reply: (v: { text: string }) => void = () => {};
		postForm.mockImplementationOnce(() => new Promise<{ text: string }>((r) => (reply = r)));
		const props = render({ onvoicelive: vi.fn() });
		await tap(mic());
		vi.advanceTimersByTime(4_000);
		fire(trailing()[0], 'click');
		await settle();
		expect(bar()?.dataset.phase).toBe('transcribing');
		expect(trailing()[0].disabled).toBe(true);
		reply({ text: 'late words' });
		await settle();
		expect(props.onsend).toHaveBeenCalledWith('late words', true);
	});

	it('a hold released without auto-send still lands in the draft', async () => {
		const props = render();
		await tap(mic(), 3_000);
		expect(postForm).toHaveBeenCalledTimes(1);
		expect(props.onsend).not.toHaveBeenCalled();
		expect(box().value.trim()).toBe('dictated words');
	});
});

describe('composer voice mode', () => {
	it('stays in the composer: quit, waveform, status and Send now, with Mute in the Send slot', () => {
		const { live } = renderLive('listening');
		const composer = document.querySelector('[data-journey="composer"]') as HTMLElement;
		const barButtons = () =>
			[...(liveBar()?.querySelectorAll('button') ?? [])].map((b) => b.getAttribute('aria-label'));
		expect(composer.querySelector('.field [data-journey="voice-live"]')).toBe(liveBar());
		expect(liveBar()?.dataset.status).toBe('listening');
		expect(liveBar()?.textContent).toContain('Listening');
		expect(liveBar()?.querySelector('.wave')).not.toBeNull();
		expect(barButtons()).toEqual(['Send now']);
		expect(named('Send now')?.disabled).toBe(true);
		expect(trailing().map((b) => b.textContent?.trim())).toEqual(['Mute']);
		expect(trailing()[0].getAttribute('aria-label')).toBe('Mute microphone');
		expect(sendButton()).toBeNull();
		fire(trailing()[0], 'click');
		expect(live.muted).toBe(true);
		expect(trailing().map((b) => b.textContent?.trim())).toEqual(['Unmute']);
		expect(liveBar()?.textContent).toContain('Muted');
		expect(liveBar()?.textContent).not.toContain('Listening');
		expect(trailing()[0].getAttribute('aria-label')).toBe('Unmute microphone');
		expect(trailing()[0].hasAttribute('aria-pressed')).toBe(false);
		expect(barButtons()).toEqual([]);
	});

	it('names each status and offers to stop the reading only while speaking', () => {
		const { live } = renderLive('warming');
		expect(liveBar()?.textContent).toContain('Warming up…');
		expect(named('Stop reading')).toBeNull();
		live.status = 'speaking';
		flushSync();
		expect(liveBar()?.textContent).toContain('Speaking');
		fire(named('Stop reading')!, 'click');
		expect(live.interrupt).toHaveBeenCalledTimes(1);
	});

	it('draws the microphone level as a waveform and flattens it while muted', () => {
		const { live } = renderLive('listening');
		live.level = 0.4;
		vi.advanceTimersByTime(400);
		flushSync();
		const last = () => liveBar()!.querySelector<HTMLElement>('.wave i:last-child')!.style.transform;
		const loud = last();
		expect(loud).toMatch(/^scaleY\(0\.[2-9]/);
		live.toggleMute();
		vi.advanceTimersByTime(400);
		flushSync();
		expect(last()).toBe('scaleY(0.08)');
	});

	it('shows the transcript until its voice message lands in the conversation', () => {
		const { live, props } = renderLive('thinking');
		live.transcript = 'what is two plus two';
		flushSync();
		const composer = document.querySelector('[data-journey="composer"]') as HTMLElement;
		expect(composer.textContent).toContain('what is two plus two');
		props.liveLanded = true;
		flushSync();
		expect(composer.textContent).not.toContain('what is two plus two');
	});

	it('takes no attachment while talking', () => {
		renderLive('listening', { supportsAttachments: true });
		expect(document.querySelector<HTMLButtonElement>('[data-journey="attach"]')?.disabled).toBe(true);
	});
});

describe('composer voice modes', () => {
	beforeEach(() => settings.setVoice({ mode: 'mic' }));
	afterEach(() => settings.setVoice({ mode: 'mic' }));

	it('the arrow opens the three modes with the current one checked', async () => {
		render({ onvoicelive: vi.fn(), live: new FakeLive() });
		await openModes();
		const rows = [...document.querySelectorAll('[role="menuitemcheckbox"]')];
		expect(rows.map((b) => b.querySelector('.words span')?.textContent)).toEqual(['Mic', 'Voice', 'Whisper']);
		expect(rows.map((b) => b.getAttribute('aria-checked'))).toEqual(['true', 'false', 'false']);
	});

	it('offers no modes where voice mode is unavailable, whatever was picked before', () => {
		settings.setVoice({ mode: 'whisper' });
		render();
		expect(voiceButtons()).toEqual([voiceButton()]);
		expect(voiceButton().dataset.mode).toBe('mic');
	});

	it.each(['Voice', 'Whisper'])('picking %s starts it, and one tap starts it from then on', async (name) => {
		const live = new FakeLive();
		const onvoicelive = vi.fn(() => {
			live.whisper = settings.voice.mode === 'whisper';
			live.status = live.active ? 'off' : 'listening';
		});
		render({ onvoicelive, live });
		await pick(name);
		const mode = name.toLowerCase();
		expect(settings.voice.mode).toBe(mode);
		expect(onvoicelive).toHaveBeenCalledTimes(1);
		expect(liveBar()).not.toBeNull();
		expect(voiceButton().dataset.mode).toBe(mode);
		expect(voiceButton().getAttribute('aria-label')).toBe('Leave voice mode');

		voiceButton().click();
		await settle();
		expect(liveBar()).toBeNull();
		expect(voiceButton().dataset.mode).toBe(mode);
		voiceButton().click();
		await settle();
		expect(liveBar()).not.toBeNull();
		expect(bar()).toBeNull();
	});

	it('draws a different icon for each mode', () => {
		render({ onvoicelive: vi.fn(), live: new FakeLive() });
		const icons = (['mic', 'voice', 'whisper'] as const).map((mode) => {
			settings.setVoice({ mode });
			flushSync();
			const svg = voiceButton().querySelector('svg');
			return [...(svg?.children ?? [])].map((el) => el.outerHTML).join('');
		});
		expect(icons.every(Boolean)).toBe(true);
		expect(new Set(icons).size).toBe(3);
	});

	it('moving from voice to the mic keeps what was being said', async () => {
		const { onvoicelive } = renderLive('listening');
		await pick('Mic');
		expect(onvoicelive).toHaveBeenCalledWith(true);
		expect(liveBar()).toBeNull();
		expect(bar()?.dataset.phase).toBe('recording');
		expect(settings.voice.mode).toBe('mic');
	});

	it('moving from the mic to voice keeps the dictation as draft', async () => {
		const live = new FakeLive();
		const onvoicelive = vi.fn(() => (live.status = 'listening'));
		render({ onvoicelive, live });
		await tap(mic());
		vi.advanceTimersByTime(3000);
		await pick('Voice');
		expect(onvoicelive).toHaveBeenCalledTimes(1);
		expect(liveBar()).not.toBeNull();
		expect(postForm).toHaveBeenCalledTimes(1);
		expect(box().value.trim()).toBe('dictated words');
	});

	it('moving between voice and whisper does not restart voice', async () => {
		const { live, onvoicelive } = renderLive('listening');
		await pick('Whisper');
		expect(settings.voice.mode).toBe('whisper');
		expect(onvoicelive).not.toHaveBeenCalled();
		expect(live.active).toBe(true);
	});

	it.each(['ArrowUp', 'ArrowDown'])('%s on the voice button opens the modes', async (key) => {
		const panel = () => document.querySelector<HTMLElement>('[popover][role="menu"]')!;
		render({ onvoicelive: vi.fn() });
		Object.assign(panel(), { showPopover: () => togglePopover(panel(), 'open') });
		voiceButton().dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
		await settle();
		expect(arrow().getAttribute('aria-expanded')).toBe('true');
		expect(modeRow('Whisper')).toBeDefined();
		expect(bar()).toBeNull();
	});
});
