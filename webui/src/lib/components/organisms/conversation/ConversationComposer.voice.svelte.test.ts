// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { ScrollController } from './scroll.svelte';
import ConversationComposer from './ConversationComposer.svelte';
import type { LiveStatus, LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
import { liveSession } from '#lib/voice/liveSession.svelte.ts';
import { attachmentStore } from '#lib/attachmentStore.ts';
import { settings } from '#lib/settings.svelte.ts';

const { postForm } = vi.hoisted(() => ({ postForm: vi.fn(async () => ({ text: 'dictated words' })) }));

vi.mock('#lib/api.ts', async (importOriginal) => {
	const real = await importOriginal<typeof import('#lib/api.ts')>();
	return { ...real, api: { ...real.api, postForm } };
});
vi.mock('@tanstack/svelte-query', async (importOriginal) => ({
	...(await importOriginal<typeof import('@tanstack/svelte-query')>()),
	useQueryClient: () => ({ invalidateQueries: vi.fn() })
}));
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
let comp: (ReturnType<typeof mount> & { addFiles: (files: File[]) => void }) | null = null;

beforeEach(async () => {
	localStorage.clear();
	await attachmentStore.clearAll();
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
	over: {
		onvoicelive?: () => void;
		live?: FakeLive;
		supportsAttachments?: boolean;
		stageFiles?: (files: File[]) => Promise<{ paths: string[] }>;
	} = {}
) {
	const props = $state({
		session: { id: ID, adapter_id: 'claude-code', status: 'active' } as SessionListItem,
		archived: false,
		lastAgentAt: null,
		supportsAttachments: over.supportsAttachments ?? false,
		scroll: { textarea: null } as unknown as ScrollController,
		onsend: vi.fn(),
		stageFiles: over.stageFiles ?? (async () => ({ paths: [] })),
		onNewFromScript: vi.fn(),
		voiceEnabled: true,
		live: over.live as unknown as LiveVoice | undefined,
		onvoicelive: over.onvoicelive
	});
	comp = mount(ConversationComposer, { target: document.body, props }) as typeof comp;
	flushSync();
	return props;
}

function renderLive(
	status: LiveStatus = 'listening',
	over: { supportsAttachments?: boolean; stageFiles?: (files: File[]) => Promise<{ paths: string[] }> } = {}
) {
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
	[...document.querySelectorAll<HTMLButtonElement>('[role="radio"]')].find((b) =>
		b.textContent?.trim().startsWith(name)
	)!;
/** The simulated DOM has no popovers: the panel opens on the event a browser fires. */
const togglePopover = (panel: Element, newState: 'open' | 'closed') =>
	panel.dispatchEvent(Object.assign(new Event('toggle'), { newState }));
const openModes = async () => {
	togglePopover(document.querySelector('[data-journey="voice-controls"] [popover]')!, 'open');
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

	describe('with something attached', () => {
		const shot = () => new File(['x'], 'shot.png', { type: 'image/png' });
		const notes = () => new File(['log'], 'notes.txt', { type: 'text/plain' });
		const uploaded = async (files: File[]) => ({ paths: files.map((f) => `/up/${f.name}`) });
		async function dictate(file: File, stageFiles: typeof uploaded, draft = '') {
			const props = render({ onvoicelive: vi.fn(), supportsAttachments: true, stageFiles });
			await settle();
			if (draft) type(draft);
			comp?.addFiles([file]);
			await vi.waitFor(() => expect(document.querySelector('.attachments')?.textContent).toContain(file.name));
			await tap(mic());
			vi.advanceTimersByTime(4_000);
			fire(trailing()[0], 'click');
			await settle();
			await settle();
			return props;
		}

		it.each([
			['a picture', shot, '[shot.png]\ndictated words\n\nAttached file:\n- /up/shot.png'],
			['a file', notes, 'dictated words\n\nAttached file:\n- /up/notes.txt']
		])('Send takes %s along, and leaves what was typed', async (_, file, sent) => {
			const props = await dictate(file(), uploaded, 'half a thought');
			expect(props.onsend).toHaveBeenCalledWith(sent, true);
			expect(box().value).toBe('half a thought');
			expect(document.querySelector('.attachments')).toBeNull();
		});

		it('an upload that fails sends nothing and keeps both', async () => {
			const props = await dictate(notes(), async () => {
				throw new Error('refused');
			});
			expect(props.onsend).not.toHaveBeenCalled();
			expect(box().value).toContain('dictated words');
			expect(document.querySelector('.attachments')?.textContent).toContain('notes.txt');
		});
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
	it('takes the place of the message in one line: waveform, status, Send now while it hears, Mute at the end', () => {
		const { live } = renderLive('listening');
		expect(document.querySelector('.field .overlay')?.contains(liveBar())).toBe(true);
		expect(liveBar()?.dataset.status).toBe('listening');
		expect(liveBar()?.textContent).toContain('Listening');
		expect(liveBar()?.querySelector('.wave')).not.toBeNull();
		expect(named('Send now')).toBeNull();
		live.hearing = true;
		flushSync();
		fire(named('Send now')!, 'click');
		expect(live.sendNow).toHaveBeenCalledTimes(1);
		expect(sendButton()).toBeFalsy();
		expect(trailing()).toEqual([named('Mute microphone')]);
		fire(named('Mute microphone')!, 'click');
		expect(live.muted).toBe(true);
		expect(liveBar()?.textContent).toContain('Muted');
		expect(liveBar()?.textContent).not.toContain('Listening');
		expect(named('Unmute microphone')?.textContent?.trim()).toBe('Unmute');
		expect(line(), 'its buttons do not open the field').not.toBeNull();
	});

	const line = () => named('Write a message');
	const key = (el: Element, key: string) => {
		const e = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
		el.dispatchEvent(e);
		flushSync();
		return e;
	};
	const paste = (text: string) => {
		const e = new Event('paste', { bubbles: true, cancelable: true });
		Object.assign(e, { clipboardData: { getData: () => text, items: [], files: [] } });
		line()!.dispatchEvent(e);
		flushSync();
	};

	it.each<[string, string, () => void]>([
		['a click', '', () => fire(line()!, 'click')],
		['Enter', '', () => expect(key(line()!, 'Enter').defaultPrevented).toBe(true)],
		['a letter, which goes on into the field', '', () => expect(key(line()!, 'h').defaultPrevented).toBe(false)],
		['a paste', 'https://acme.test', () => paste('https://acme.test')]
	])('%s turns the line into the message, caret in it, and the call goes on', async (_, value, open) => {
		const { live, onvoicelive } = renderLive('listening');
		open();
		await settle();
		expect(document.activeElement).toBe(box());
		expect(box().value).toBe(value);
		expect(liveBar()).toBeNull();
		expect(trailing()[0]).toBe(sendButton());
		expect([live.active, live.muted]).toEqual([true, false]);
		expect(onvoicelive).not.toHaveBeenCalled();
	});

	it('Tab and shortcuts leave the line as it is', () => {
		renderLive('listening');
		for (const k of ['Tab', 'Escape', 'ArrowUp', 'Shift']) key(line()!, k);
		expect(line()).not.toBeNull();
	});

	it('an empty field goes back to the line with Escape or when left, a draft stays', async () => {
		renderLive('listening');
		const escaped = vi.fn();
		window.addEventListener('keydown', escaped);
		fire(line()!, 'click');
		key(box(), 'Escape');
		await settle();
		expect(liveBar()).not.toBeNull();
		expect(document.activeElement).toBe(line());
		expect(escaped, 'the drawer does not close with it').not.toHaveBeenCalled();
		window.removeEventListener('keydown', escaped);

		fire(line()!, 'click');
		box().blur();
		await settle();
		expect(liveBar()).not.toBeNull();

		fire(line()!, 'click');
		type('half a tho');
		key(box(), 'Escape');
		box().blur();
		await settle();
		expect(liveBar()).toBeNull();
		expect(box().value).toBe('half a tho');
		box().focus();
		type('');
		await settle();
		expect(liveBar(), 'emptied, but still being written in').toBeNull();
		box().blur();
		await settle();
		expect(liveBar()).not.toBeNull();
	});

	it('a file alone does not open the field', async () => {
		renderLive('listening', { supportsAttachments: true });
		comp?.addFiles([new File(['x'], 'notes.pdf', { type: 'application/pdf' })]);
		await settle();
		expect(document.querySelector('.attachments')).not.toBeNull();
		expect(liveBar()).not.toBeNull();
		key(line()!, 'h');
		expect(box().value).toContain('[notes.pdf]');
		expect(box().selectionStart, 'typed on after its marker').toBe(box().value.length);
	});

	it.each([
		['Enter', () => box().dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }))],
		['Send', () => sendButton()?.click()]
	])('what is typed meanwhile goes out with %s and leaves the call alone', async (_, go) => {
		const { live, onvoicelive, props } = renderLive('listening');
		box().focus();
		type('https://acme.test/widgets');
		live.status = 'speaking';
		flushSync();
		live.status = 'listening';
		flushSync();
		expect(document.activeElement).toBe(box());
		go();
		await settle();
		expect(props.onsend).toHaveBeenCalledExactlyOnceWith('https://acme.test/widgets', false, 'auto');
		expect(box().value).toBe('');
		expect(liveBar(), 'the line is back').not.toBeNull();
		expect(document.activeElement).toBe(line());
		expect(onvoicelive).not.toHaveBeenCalled();
		expect([live.active, live.muted]).toEqual([true, false]);
		for (const did of [live.interrupt, live.sendNow]) expect(did).not.toHaveBeenCalled();
	});

	it('text inserted during a call opens the field and is typed on', async () => {
		renderLive('listening');
		await (comp as unknown as { insertText(text: string): Promise<void> }).insertText('from a pane');
		await settle();
		expect(box().value).toContain('from a pane');
		expect(liveBar()).toBeNull();
		expect(document.activeElement).toBe(box());
	});

	it.each([
		['the typed message', false, 'look [shot.png]\n\nAttached file:\n- /up/shot.png'],
		['the spoken one, which left first', true, 'look']
	])('what is attached goes with %s only', async (_, spokenFirst, sent) => {
		const reaches = vi.spyOn(liveSession, 'reaches').mockReturnValue(true);
		const attach = vi.spyOn(liveSession.voice, 'attach').mockImplementation(() => {});
		let uploads = 0;
		let done: () => void = () => {};
		const stageFiles = async (files: File[]) => {
			// The first upload is for the voice, the second for the typed message.
			if (++uploads === 2) await new Promise<void>((r) => (done = r));
			return { paths: files.map((f) => `/up/${f.name}`) };
		};
		const { props } = renderLive('listening', { supportsAttachments: true, stageFiles });
		await settle();
		type('look ');
		comp?.addFiles([new File(['x'], 'shot.png', { type: 'image/png' })]);
		await vi.waitFor(() => expect(attach).toHaveBeenLastCalledWith(ID, expect.any(String), ['/up/shot.png']));
		const staged = attach.mock.lastCall![1];
		sendButton()?.click();
		await settle();
		expect(attach, 'taken back from the voice').toHaveBeenLastCalledWith(ID, staged, []);
		if (spokenFirst) liveSession.files.gone(staged);
		done();
		await settle();
		await settle();
		expect(props.onsend).toHaveBeenCalledTimes(1);
		const [body] = vi.mocked(props.onsend).mock.lastCall as unknown as [string];
		if (spokenFirst) expect(body.trim()).toBe(sent);
		else {
			expect(body).toContain('/up/shot.png');
			expect(body.match(/shot\.png/g)?.length).toBeGreaterThan(0);
		}
		expect(document.querySelector('.attachments')).toBeNull();
		expect(box().value).toBe('');
		reaches.mockRestore();
		attach.mockRestore();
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

	it('leaves what the user says to the subtitles', () => {
		const { live } = renderLive('thinking');
		live.transcript = 'what is two plus two';
		flushSync();
		expect(document.querySelector('[data-journey="composer"]')?.textContent).not.toContain('what is two plus two');
	});

	it('what is attached while talking goes with the next message, then leaves the field', async () => {
		const reaches = vi.spyOn(liveSession, 'reaches').mockReturnValue(true);
		const attach = vi.spyOn(liveSession.voice, 'attach').mockImplementation(() => {});
		const stageFiles = vi.fn(async (files: File[]) => ({ paths: files.map((f) => `/up/${f.name}`) }));
		const { props } = renderLive('listening', { supportsAttachments: true, stageFiles });
		await settle();
		expect(document.querySelector<HTMLButtonElement>('[data-journey="attach"]')?.disabled).toBe(false);
		type('a thought');
		comp?.addFiles([new File(['x'], 'shot.png', { type: 'image/png' })]);
		await vi.waitFor(() => expect(attach).toHaveBeenLastCalledWith(ID, expect.any(String), ['/up/shot.png']));
		// The list refreshes: a new object, the same session.
		for (let i = 0; i < 3; i++) {
			props.session = { ...props.session };
			await settle();
		}
		expect(document.querySelector('.attachments')?.textContent).toContain('shot.png');
		expect(stageFiles).toHaveBeenCalledTimes(1);
		liveSession.files.gone(attach.mock.lastCall![1]);
		flushSync();
		expect(document.querySelector('.attachments')).toBeNull();
		expect(box().value.trim()).toBe('a thought');
		reaches.mockRestore();
		attach.mockRestore();
	});
});

describe('composer voice modes', () => {
	beforeEach(() => settings.setVoice({ mode: 'mic' }));
	afterEach(() => settings.setVoice({ mode: 'mic' }));

	it('the arrow opens the three modes with the current one checked', async () => {
		render({ onvoicelive: vi.fn(), live: new FakeLive() });
		await openModes();
		const rows = [...document.querySelectorAll('[role="radio"]')];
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
		expect(live.active).toBe(true);
		expect(postForm).toHaveBeenCalledTimes(1);
		expect(box().value.trim()).toBe('dictated words');
		expect(liveBar(), 'a draft is not hidden by the call').toBeNull();
	});

	it('moving between voice and whisper does not restart voice', async () => {
		const { live, onvoicelive } = renderLive('listening');
		await pick('Whisper');
		expect(settings.voice.mode).toBe('whisper');
		expect(onvoicelive).not.toHaveBeenCalled();
		expect(live.active).toBe(true);
	});

	it.each(['ArrowUp', 'ArrowDown'])('%s on the voice button opens the modes', async (key) => {
		const panel = () => document.querySelector<HTMLElement>('[data-journey="voice-controls"] [popover]')!;
		render({ onvoicelive: vi.fn() });
		Object.assign(panel(), { showPopover: () => togglePopover(panel(), 'open') });
		voiceButton().dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
		await settle();
		expect(arrow().getAttribute('aria-expanded')).toBe('true');
		expect(modeRow('Whisper')).toBeDefined();
		expect(bar()).toBeNull();
	});
});
