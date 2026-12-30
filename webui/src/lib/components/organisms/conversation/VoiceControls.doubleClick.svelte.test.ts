// @vitest-environment happy-dom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { SessionListItem } from '@bindings/SessionListItem';
import { settings } from '#lib/settings.svelte.ts';
import type { DictationSession } from '#lib/voice/dictationSession.svelte.ts';
import VoiceControls from './VoiceControls.svelte';

const session = (id: string) => ({ id }) as SessionListItem;
let comp: ReturnType<typeof mount> | null = null;
const props = $state({
	dictation: { active: false, phase: 'idle' } as unknown as DictationSession,
	session: session('a'),
	live: undefined as { whisper: boolean } | undefined,
	onlive: () => {
		props.live = props.live ? undefined : { whisper: false };
	}
});

beforeEach(() => {
	vi.useFakeTimers();
	settings.setVoice({ mode: 'voice' });
	props.live = undefined;
	props.session = session('a');
	comp = mount(VoiceControls, { target: document.body, props });
	flushSync();
});
afterEach(() => {
	if (comp) unmount(comp);
	document.body.innerHTML = '';
	vi.useRealTimers();
});

const click = () => {
	document.querySelector<HTMLButtonElement>('button[data-mode]')!.click();
	flushSync();
};

it('a double click hangs up, and does not call again', () => {
	click();
	expect(!!props.live).toBe(true);
	click();
	vi.advanceTimersByTime(570);
	click();
	expect(!!props.live, 'the second click of a double click').toBe(false);
	vi.advanceTimersByTime(700);
	click();
	expect(!!props.live, 'a tap too many, 1.3 s later').toBe(false);
	vi.advanceTimersByTime(300);
	click();
	expect(!!props.live, 'later it is a new call').toBe(true);
});

it('another session can be called at once', () => {
	click();
	click();
	props.session = session('b');
	flushSync();
	click();
	expect(!!props.live).toBe(true);
});
