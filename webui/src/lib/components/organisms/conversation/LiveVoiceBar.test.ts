// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from 'vitest';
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
		...state
	} as unknown as LiveVoice;
	comp = mount(LiveVoiceBar, { target: document.body, props: { voice } });
	flushSync();
	return voice;
}

const status = () => document.querySelector('.status');

describe('LiveVoiceBar', () => {
	it('leaves the mode and leaving voice to the voice button', () => {
		render({});
		expect(status()?.textContent).toBe('Listening');
		expect(document.querySelector('[data-journey="voice-live"] [data-mode]')).toBeNull();
		expect(document.querySelector('button[aria-label="Leave voice mode"]')).toBeNull();
	});

	it('keeps room for every word, which only the eye may see', () => {
		render({ status: 'thinking' });
		const room = [...document.querySelectorAll<HTMLElement>('.state [data-word]')].map((el) => el.dataset.word);
		expect(room).toEqual(expect.arrayContaining(['Listening', 'Thinking', 'Speaking', 'Muted']));
		expect(document.querySelector('.state')?.textContent?.trim()).toBe('Thinking');
	});

	it('shows a speech-to-text failure in the bar instead of listening', () => {
		const message = 'speech-to-text unavailable: transcription failed: 500';
		render({ error: message });
		expect(status()?.textContent).toBe(message);
		expect(status()?.classList.contains('error')).toBe(true);
		expect(document.body.textContent).not.toContain('Listening');
		expect(document.querySelector('.wave'), 'the words get the room').toBeNull();
	});
});
