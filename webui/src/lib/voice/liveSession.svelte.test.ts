// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { LiveVoice } from './liveVoice.svelte';
import { LIVE_STATE_EVENT, LiveSession } from './liveSession.svelte';

function fake() {
	const v = {
		status: 'off',
		muted: false,
		get active() {
			return v.status !== 'off' && v.status !== 'error';
		},
		start: vi.fn(() => (v.status = 'connecting')),
		stop: vi.fn(() => (v.status = 'off')),
		finish: vi.fn(() => (v.status = 'off')),
		reconnect: vi.fn(),
		setMuted: vi.fn((on: boolean) => (v.muted = on))
	};
	return v;
}

describe('LiveSession', () => {
	let v: ReturnType<typeof fake>;
	let s: LiveSession;
	const heard: unknown[] = [];
	const listen = (e: Event) => heard.push((e as CustomEvent).detail);
	beforeEach(() => {
		v = fake();
		s = new LiveSession(v as unknown as LiveVoice);
		heard.length = 0;
		window.addEventListener(LIVE_STATE_EVENT, listen);
	});
	afterEach(() => window.removeEventListener(LIVE_STATE_EVENT, listen));

	it('is live for one session at a time: starting another ends the first, keeping its last words', () => {
		s.start('a', 'Alpha');
		expect(v.start).toHaveBeenLastCalledWith('a');
		expect([s.isFor('a'), s.isFor('b')]).toEqual([true, false]);
		s.start('a', 'Alpha');
		expect(v.start).toHaveBeenCalledTimes(1);
		s.start('b', 'Beta');
		expect(v.finish).toHaveBeenCalledTimes(1);
		expect(v.start).toHaveBeenLastCalledWith('b');
		expect([s.isFor('a'), s.isFor('b')]).toEqual([false, true]);
	});

	it('stays active for a native shell while muted and reconnecting', () => {
		s.start('a', 'Alpha');
		v.muted = true;
		v.status = 'reconnecting';
		s.publish();
		expect(heard).toEqual([
			{ active: true, status: 'reconnecting', muted: true, sessionId: 'a', sessionName: 'Alpha' }
		]);
	});

	it('checks the connection each time a native shell syncs', () => {
		s.start('a', 'Alpha');
		s.command('sync');
		s.command('sync');
		expect(v.reconnect).toHaveBeenCalledTimes(2);
		expect(heard).toHaveLength(2);
	});

	it('obeys commands that name a state, and ignores the rest', () => {
		s.command('mute');
		expect(v.setMuted).not.toHaveBeenCalled();
		s.command('sync');
		expect(heard).toEqual([{ active: false, status: 'off', muted: false, sessionId: null, sessionName: '' }]);
		s.start('a', 'Alpha');
		s.command('mute');
		s.command('mute');
		expect(v.muted).toBe(true);
		s.command('unmute');
		expect(v.muted).toBe(false);
		s.command('explode');
		expect(s.active).toBe(true);
		s.command('stop');
		expect(s.active).toBe(false);
		expect(v.finish, 'the last words are still delivered').toHaveBeenCalledOnce();
		expect(v.stop).not.toHaveBeenCalled();
	});
});
