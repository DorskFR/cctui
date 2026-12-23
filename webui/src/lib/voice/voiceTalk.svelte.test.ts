import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { LINGER_MS, SAID_MS, VoiceTalk } from './voiceTalk.svelte.ts';

describe('what a voice bubble says', () => {
	beforeEach(() => void vi.useFakeTimers());
	afterEach(() => void vi.useRealTimers());

	it('grows sentence by sentence and closes a moment after the last', () => {
		const t = new VoiceTalk();
		t.on({ type: 'said', session: 'a', text: 'Is it done?' });
		expect(t.speech).toEqual({ kind: 'said', text: 'Is it done?' });
		t.on({ type: 'speaks', session: 'a', text: 'Yes.' });
		vi.advanceTimersByTime(SAID_MS * 2);
		t.on({ type: 'speaks', session: 'a', text: 'Since noon.' });
		expect(t.speech).toEqual({ kind: 'speaks', text: 'Yes. Since noon.' });
		t.on({ type: 'silent' });
		vi.advanceTimersByTime(LINGER_MS - 1);
		expect(t.speech).not.toBeNull();
		vi.advanceTimersByTime(1);
		expect(t.speech).toBeNull();
	});

	it('starts anew beside another session', () => {
		const t = new VoiceTalk();
		t.on({ type: 'speaks', session: 'a', text: 'Yes.' });
		t.on({ type: 'speaks', session: 'b', text: 'Home.' });
		expect([t.session, t.speech]).toEqual(['b', { kind: 'speaks', text: 'Home.' }]);
	});

	it('keeps a question until it is answered', () => {
		const t = new VoiceTalk();
		t.on({ type: 'ask', session: 'a', text: 'Home what is left', sessions: ['b', 'a'] });
		t.on({ type: 'speaks', session: 'a', text: 'For Home, yes or no?' });
		t.on({ type: 'silent' });
		vi.advanceTimersByTime(60_000);
		expect(t.speech?.kind).toBe('ask');
		t.on({ type: 'said', session: 'a', text: 'Yes.' });
		expect(t.speech?.kind).toBe('said');
	});

	it('follows a session that is renewed', () => {
		const t = new VoiceTalk();
		t.on({ type: 'waiting', sessions: ['a', 'b'] });
		t.on({ type: 'speaks', session: 'a', text: 'Yes.' });
		t.on({ type: 'superseded', from: 'a', to: 'a2' });
		expect([t.session, t.waiting]).toEqual(['a2', ['a2', 'b']]);
	});
});
