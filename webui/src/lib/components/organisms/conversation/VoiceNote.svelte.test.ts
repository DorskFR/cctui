// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { settings } from '#lib/settings.svelte.ts';
import { liveSession } from '#lib/voice/liveSession.svelte.ts';
import VoiceNote from './VoiceNote.svelte';

describe('a voice note that has just come', () => {
	let notes = 0;
	let play: ReturnType<typeof vi.spyOn>;
	let shown: ReturnType<typeof mount> | null = null;

	const arrives = () => {
		const noteId = `n${++notes}`;
		shown = mount(VoiceNote, {
			target: document.body,
			props: { sessionId: 'h', noteId, text: 'Done.', ts: Date.now() }
		});
		flushSync();
		return noteId;
	};

	beforeEach(() => {
		vi.useFakeTimers();
		settings.setVoice({ autoPlayVoiceNotes: true });
		play = vi.spyOn(HTMLMediaElement.prototype, 'play').mockResolvedValue();
	});
	afterEach(() => {
		if (shown) void unmount(shown);
		shown = null;
		liveSession.away = false;
		vi.restoreAllMocks();
		vi.useRealTimers();
	});

	it('plays by itself when the user wants that', () => {
		arrives();
		expect(play).toHaveBeenCalledOnce();
	});

	it('does not while the voice is on another device', () => {
		liveSession.away = true;
		arrives();
		expect(play).not.toHaveBeenCalled();
	});

	it('is left to a call that says it, also when the call learns of it later', () => {
		vi.spyOn(liveSession, 'active', 'get').mockReturnValue(true);
		const says = vi.spyOn(liveSession.voice, 'saysNote').mockReturnValue(false);
		const noteId = arrives();
		expect(play).not.toHaveBeenCalled();
		says.mockImplementation((id) => id === noteId);
		vi.advanceTimersByTime(2000);
		expect(play).not.toHaveBeenCalled();
		arrives();
		vi.advanceTimersByTime(2000);
		expect(play, 'one the call does not say').toHaveBeenCalledOnce();
	});
});
