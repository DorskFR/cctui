// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { ScrollController } from './scroll.svelte';
import ConversationComposer from './ConversationComposer.svelte';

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

function render(over: { onvoicelive?: () => void; voiceLive?: boolean; supportsAttachments?: boolean } = {}) {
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
		voiceLive: over.voiceLive ?? false,
		onvoicelive: over.onvoicelive
	});
	comp = mount(ConversationComposer, { target: document.body, props });
	flushSync();
	return props;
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
const mic = () => document.querySelector<HTMLButtonElement>('button[aria-label^="Dictate"]')!;
const bar = () => document.querySelector<HTMLElement>('[data-journey="voice-recording"]');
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
		expect(document.querySelectorAll('[data-journey="composer"] [data-journey="voice-controls"] button')).toHaveLength(1);
		type('hello');
		expect(sendButton()?.disabled).toBe(false);
		type('   ');
		expect(sendButton()?.disabled).toBe(true);
	});

	it('has no caret menu next to the mic', () => {
		render({ onvoicelive: vi.fn() });
		expect(document.querySelector('button[aria-label="More voice options"]')).toBeNull();
	});

	it('tap records, tapping the same button again switches to live voice, and Send stays put', async () => {
		const onvoicelive = vi.fn();
		const props = render({ onvoicelive });
		const send = sendButton();
		fire(voiceButton(), 'pointerdown');
		await settle();
		vi.advanceTimersByTime(80);
		fire(document.body, 'pointerup');
		await settle();
		expect(bar()?.dataset.phase).toBe('recording');
		expect(voiceButton().getAttribute('aria-label')).toBe('Switch to voice mode');
		expect(sendButton()).toBe(send);
		vi.advanceTimersByTime(2000);
		fire(voiceButton(), 'pointerdown');
		await settle();
		fire(document.body, 'pointerup');
		await settle();
		expect(onvoicelive).toHaveBeenCalledTimes(1);
		expect(bar()).toBeNull();
		expect(postForm).not.toHaveBeenCalled();
		props.voiceLive = true;
		flushSync();
		expect(document.querySelector('[data-journey="composer"]')?.classList.contains('live')).toBe(true);
		props.voiceLive = false;
		flushSync();
		expect(sendButton()).not.toBeNull();
		expect(voiceButton().dataset.mode).toBe('dictate');
	});

	it('without voice mode a second tap stops and sends the dictation', async () => {
		render();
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
	it('records inside the composer and lands the transcript in the draft', async () => {
		render({ onvoicelive: vi.fn() });
		fire(mic(), 'pointerdown');
		await settle();
		vi.advanceTimersByTime(80);
		fire(document.body, 'pointerup');
		await settle();
		const field = document.querySelector('[data-journey="composer"] .field') as HTMLElement;
		expect(field.querySelector('[data-journey="voice-recording"]')).toBe(bar());
		expect(bar()?.dataset.phase).toBe('recording');
		expect(field.contains(voiceButton())).toBe(true);
		vi.advanceTimersByTime(4_000);
		flushSync();
		expect(bar()?.textContent).toContain('0:04');
		fire(bar()!.querySelector('button[aria-label="Stop and send"]')!, 'click');
		await settle();
		expect(postForm).toHaveBeenCalledTimes(1);
		expect(bar()).toBeNull();
		expect(box().value.trim()).toBe('dictated words');
		expect(sendButton()?.disabled).toBe(false);
	});
});
