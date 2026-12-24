import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { DictationPhase } from './dictationSession.svelte.ts';
import { PRESS_DEBOUNCE_MS, PushToTalk, REPLAY_MS, silentWav } from './pushToTalk.ts';

function setup() {
	const events = new EventTarget();
	const page = Object.assign(new EventTarget(), { visibilityState: 'visible' as const });
	const handlers = new Map<string, (() => void) | null>();
	const el = Object.assign(new EventTarget(), {
		paused: true,
		play: vi.fn(async () => {
			el.paused = false;
		})
	});
	const track = { el: el as unknown as HTMLMediaElement, dispose: vi.fn() };
	const silence = vi.fn(() => track);
	let now = 0;
	const ptt = new PushToTalk({
		events: () => events,
		page: () => page,
		mediaSession: () => ({
			setActionHandler: (a, h) => void handlers.set(a, h as (() => void) | null)
		}),
		silence,
		now: () => now
	});
	return {
		ptt,
		events,
		handlers,
		el,
		track,
		silence,
		press: () => handlers.get('pause')?.(),
		wait: (ms: number) => (now += ms)
	};
}

function target(phase: DictationPhase = 'idle', blocked = false) {
	const session = {
		phase,
		toggle: vi.fn(() => {
			session.phase = 'recording';
		}),
		send: vi.fn(() => {
			session.phase = 'transcribing';
		})
	};
	return { session, blocked: () => blocked };
}

/** This runs without a DOM. */
const keydown = (key: string, repeat = false) =>
	Object.assign(new Event('keydown', { cancelable: true }), { key, repeat });

beforeEach(() => vi.useFakeTimers());
afterEach(() => vi.useRealTimers());

describe('push to talk with a media button', () => {
	it('starts dictation on the first press and sends it on the second', () => {
		const t = setup();
		const a = target();
		t.ptt.register(a);
		t.press();
		expect(a.session.toggle).toHaveBeenCalledOnce();
		t.press();
		expect(a.session.send, 'the same press seen twice').not.toHaveBeenCalled();
		t.wait(PRESS_DEBOUNCE_MS);
		t.press();
		expect(a.session.send).toHaveBeenCalledOnce();
		t.wait(PRESS_DEBOUNCE_MS);
		t.press();
		expect(a.session.toggle).toHaveBeenCalledOnce();
	});

	it('takes the key of a pen or keyboard, not a held one', () => {
		const t = setup();
		const a = target();
		t.ptt.register(a);
		t.events.dispatchEvent(keydown('MediaPlayPause', true));
		t.events.dispatchEvent(keydown(' '));
		expect(a.session.toggle).not.toHaveBeenCalled();
		t.events.dispatchEvent(keydown('MediaPlayPause'));
		expect(a.session.toggle).toHaveBeenCalledOnce();
	});

	it('goes to the composer focused last, and leaves live voice alone', () => {
		const t = setup();
		const [a, b, live] = [target(), target(), target('idle', true)];
		t.ptt.register(a);
		t.ptt.register(b);
		t.ptt.focus(a);
		t.press();
		expect(a.session.toggle).toHaveBeenCalledOnce();
		expect(b.session.toggle).not.toHaveBeenCalled();
		t.ptt.register(live);
		t.wait(PRESS_DEBOUNCE_MS);
		t.press();
		expect(live.session.toggle).not.toHaveBeenCalled();
	});

	it('holds the button only while a composer is registered', async () => {
		const t = setup();
		expect(t.silence).not.toHaveBeenCalled();
		const off = t.ptt.register(target());
		expect(t.el.play).toHaveBeenCalledOnce();
		t.el.paused = true;
		t.el.dispatchEvent(new Event('pause'));
		await vi.advanceTimersByTimeAsync(REPLAY_MS);
		expect(t.el.play, 'the microphone paused it').toHaveBeenCalledTimes(2);
		off();
		expect(t.ptt.listening).toBe(false);
		expect(t.track.dispose).toHaveBeenCalledOnce();
		expect(t.handlers.get('play')).toBeNull();
	});

	it('plays plain silence', async () => {
		const wav = new Uint8Array(await silentWav(1, 100).arrayBuffer());
		expect(wav).toHaveLength(144);
		expect(wav.slice(44).every((v) => v === 128)).toBe(true);
	});
});
