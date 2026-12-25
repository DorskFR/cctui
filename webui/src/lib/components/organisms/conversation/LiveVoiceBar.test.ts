// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
import LiveVoiceBar from './LiveVoiceBar.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

function render(state: Partial<LiveVoice>) {
	const voice = {
		status: 'listening',
		level: 0,
		muted: false,
		error: null,
		hearing: false,
		sendNow: vi.fn(),
		interrupt: vi.fn(),
		...state
	} as unknown as LiveVoice;
	comp = mount(LiveVoiceBar, { target: document.body, props: { voice } });
	flushSync();
	return voice;
}

const sendNow = () => document.querySelector<HTMLButtonElement>('button[aria-label="Send now"]');
const status = () => document.querySelector('.status');

describe('LiveVoiceBar', () => {
	it('sends the utterance being heard with Send now', () => {
		const voice = render({ hearing: true });
		expect(sendNow()?.disabled).toBe(false);
		sendNow()?.click();
		expect(voice.sendNow).toHaveBeenCalledTimes(1);
	});

	it('offers Send now only once there is speech to send', () => {
		render({ hearing: false });
		expect(sendNow()).toBeNull();
	});

	it('has no Send now while a reply is spoken', () => {
		render({ status: 'speaking' });
		expect(sendNow()).toBeNull();
	});

	it('leaves the mode and leaving voice to the voice button', () => {
		render({});
		expect(status()?.textContent).toBe('Listening');
		expect(document.querySelector('[data-journey="voice-live"] [data-mode]')).toBeNull();
		expect(document.querySelector('button[aria-label="Leave voice mode"]')).toBeNull();
	});

	it('shows a speech-to-text failure in the bar instead of listening', () => {
		const message = 'speech-to-text unavailable: transcription failed: 500';
		render({ error: message, hearing: true });
		expect(status()?.textContent).toBe(message);
		expect(status()?.classList.contains('error')).toBe(true);
		expect(document.body.textContent).not.toContain('Listening');
		expect(document.querySelector('.wave'), 'the words get the room').toBeNull();
		expect(sendNow()).toBeNull();
	});
});
