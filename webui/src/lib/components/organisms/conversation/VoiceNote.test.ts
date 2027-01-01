// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, expect, it, vi } from 'vitest';
import { soundsAloud, stopAloud } from '#lib/voice/playback.ts';
import VoiceNote from './VoiceNote.svelte';

afterEach(() => (document.body.innerHTML = ''));

it('a note that plays is stopped with everything else that is read', () => {
	const note = mount(VoiceNote, {
		target: document.body,
		props: { sessionId: 's', noteId: 'n', text: 'Done.', ts: 0 }
	});
	flushSync();
	const audio = document.querySelector('audio') as HTMLAudioElement;
	const pause = vi.spyOn(audio, 'pause').mockImplementation(() => void audio.dispatchEvent(new Event('pause')));
	audio.dispatchEvent(new Event('play'));
	expect(soundsAloud()).toBe(true);
	stopAloud();
	expect(pause).toHaveBeenCalledOnce();
	expect(soundsAloud()).toBe(false);
	unmount(note);
});
