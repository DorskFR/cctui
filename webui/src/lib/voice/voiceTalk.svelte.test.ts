import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { LINGER_MS, SAID_MS, SENT_MS, VoiceTalk } from './voiceTalk.svelte.ts';

describe('what a voice bubble says', () => {
	beforeEach(() => void vi.useFakeTimers());
	afterEach(() => void vi.useRealTimers());

	it('grows sentence by sentence and closes a moment after the last', () => {
		const t = new VoiceTalk();
		t.on({ type: 'said', session: 'a', text: 'Is it done?' });
		expect([t.speech, t.words]).toEqual([null, { session: 'a', text: 'Is it done?' }]);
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
		expect(t.words).toBeNull();
		t.on({ type: 'said', session: 'a', text: 'Yes.' });
		expect([t.speech, t.words?.text]).toEqual([null, 'Yes.']);
		t.on({ type: 'ask', session: 'a', text: 'Home stop', sessions: ['b', 'a'] });
		t.on({ type: 'closed' });
		expect(t.speech, 'the talk went elsewhere').toBeNull();
	});

	it('keeps the words of the user apart from a reply, until a moment after they were sent', () => {
		const t = new VoiceTalk();
		t.on({ type: 'speaks', session: 'a', text: 'Three things are left.' });
		t.on({ type: 'said', session: 'a', text: 'And' });
		t.on({ type: 'said', session: 'a', text: 'And the first one?' });
		expect([t.speech?.kind, t.words?.text]).toEqual(['speaks', 'And the first one?']);
		t.on({ type: 'settled' });
		vi.advanceTimersByTime(SENT_MS - 1);
		expect(t.words).not.toBeNull();
		vi.advanceTimersByTime(1);
		expect([t.speech?.kind, t.words]).toEqual(['speaks', null]);
	});

	it('names the session they go to while they can be stopped', () => {
		const t = new VoiceTalk();
		t.on({ type: 'said', session: 'a', text: 'Home, stop' });
		t.on({ type: 'hold', session: 'b', text: 'stop', ms: 1000 });
		vi.advanceTimersByTime(60_000);
		expect([t.session, t.speech, t.words]).toEqual(['b', { kind: 'hold', ms: 1000 }, { session: 'b', text: 'stop' }]);
		t.on({ type: 'settled' });
		expect([t.speech, t.words?.text]).toEqual([null, 'stop']);
		t.close();
		expect(t.words).toBeNull();
	});

	it('follows a session that is renewed', () => {
		const t = new VoiceTalk();
		t.on({ type: 'waiting', sessions: ['a', 'b'] });
		t.on({ type: 'speaks', session: 'a', text: 'Yes.' });
		t.on({ type: 'superseded', from: 'a', to: 'a2' });
		expect([t.session, t.waiting]).toEqual(['a2', ['a2', 'b']]);
	});
});
