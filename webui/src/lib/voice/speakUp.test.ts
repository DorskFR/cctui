import { describe, expect, it } from 'vitest';
import { LOST_MS, QUIET_MS, type Queued, REPLY_MS, sentences, SpeakUp } from './speakUp';

let n = 0;
const msg = (session: string, text: string, more: Partial<Queued> = {}): Queued => ({
	id: `m${n++}`,
	session,
	text,
	urgent: false,
	replaces: false,
	...more
});

/** Quiet for long enough from `at` on. */
const quiet = (up: SpeakUp, at: number) => up.due(true, at) ?? up.due(true, at + QUIET_MS);

describe('SpeakUp', () => {
	it('waits for a whole silence', () => {
		const up = new SpeakUp();
		up.add(msg('home', 'Done.'), 0);
		expect(up.due(true, 0)).toBeNull();
		expect(up.due(true, QUIET_MS - 1)).toBeNull();
		expect(up.due(false, QUIET_MS)).toBeNull();
		expect(up.due(true, QUIET_MS + 1), 'the silence starts over').toBeNull();
		expect(up.due(true, 2 * QUIET_MS)).toBeNull();
		expect(up.due(true, 2 * QUIET_MS + 1)).toEqual({ session: 'home', lines: ['Done.'] });
	});

	it('never lets two speak at once', () => {
		const up = new SpeakUp();
		up.add(msg('home', 'One.'), 0);
		up.add(msg('nova', 'Two.'), 1);
		expect(quiet(up, 10)?.session).toBe('home');
		expect(quiet(up, 5000)).toBeNull();
		expect(up.take('nova', 5000)).toBeNull();
		up.heard(1, 9000);
		expect(up.due(true, 9000), 'and leaves a silence between them').toBeNull();
		expect(up.due(true, 9000 + QUIET_MS)?.session).toBe('nova');
	});

	it('takes what needs the user first, then the oldest', () => {
		const up = new SpeakUp();
		up.add(msg('home', 'News.'), 0);
		up.add(msg('nova', 'Older news is here.'), 1);
		up.add(msg('work', 'May I?', { urgent: true }), 2);
		expect(up.sessions).toEqual(['work', 'home', 'nova']);
		up.add(msg('nova', 'And now I am stuck.', { urgent: true }), 3);
		expect(up.sessions, 'joined, it keeps its time').toEqual(['nova', 'work', 'home']);
	});

	it('joins the messages of one session and drops the outdated ones', () => {
		const up = new SpeakUp();
		up.add(msg('home', 'Half done.'), 0);
		up.add(msg('home', 'One test fails.'), 1);
		expect(up.take('home', 2)?.lines).toEqual(['Half done.', 'One test fails.']);
		up.stop();
		up.add(msg('home', 'All green. Shall I ship?', { replaces: true }), 3);
		expect(up.take('home', 4)?.lines).toEqual(['All green.', 'Shall I ship?']);
	});

	it('stops at once and keeps the rest, the cut sentence included', () => {
		const up = new SpeakUp();
		up.add(msg('home', 'One. Two. Three.'), 0);
		quiet(up, 0);
		up.heard(0, 100);
		up.heard(1, 200);
		up.add(msg('home', 'Four.'), 300);
		up.stop();
		expect(up.speaking).toBeNull();
		expect(up.answers(300), 'it had not finished').toBeNull();
		expect(quiet(up, 400)?.lines).toEqual(['Two.', 'Three.', 'Four.']);
	});

	it('does not repeat what was replaced while it was being said', () => {
		const up = new SpeakUp();
		up.add(msg('home', 'One. Two.'), 0);
		quiet(up, 0);
		up.add(msg('home', 'New.', { replaces: true }), 100);
		up.stop();
		expect(quiet(up, 200)?.lines).toEqual(['New.']);
	});

	it('takes the same message once, and an empty one not at all', () => {
		const up = new SpeakUp();
		const once = msg('home', 'Done.');
		up.add(once, 0);
		up.add(once, 1);
		up.add(msg('nova', '  '), 2);
		expect(up.take('home', 3)?.lines).toEqual(['Done.']);
		up.heard(1, 4);
		up.add(once, 5);
		expect(up.sessions).toEqual([]);
	});

	it('takes what follows closely for an answer, until the talk moves', () => {
		const up = new SpeakUp();
		up.add(msg('home', 'May I?'), 0);
		quiet(up, 0);
		up.heard(1, 5000);
		expect(up.answers(5000 + REPLY_MS - 1)).toBe('home');
		expect(up.answers(5000 + REPLY_MS)).toBeNull();
		up.moved();
		expect(up.answers(5001)).toBeNull();
	});

	it('gives up on a turn nothing is heard of, for good', () => {
		const up = new SpeakUp();
		up.add(msg('home', 'Done.'), 0);
		quiet(up, 0);
		up.alive(5000);
		expect(up.lost(5000 + LOST_MS - 1)).toBe(false);
		expect(up.lost(5000 + LOST_MS)).toBe(true);
		expect(up.giveUp()).toBe('home');
		expect(quiet(up, 5000 + LOST_MS)).toBeNull();
		up.add(msg('home', 'More.'), 60_000);
		expect(quiet(up, 60_000)?.lines).toEqual(['More.']);
	});

	it('follows a session into its follow-up and lets go of one that left', () => {
		const up = new SpeakUp();
		up.add(msg('home', 'Done.'), 0);
		up.add(msg('nova', 'Done.'), 1);
		up.renamed('home', 'home2');
		up.keep(['home2']);
		expect(up.sessions).toEqual(['home2']);
	});

	it('names everyone nobody heard at the end, the one cut off too', () => {
		const up = new SpeakUp();
		up.add(msg('home', 'One. Two.'), 0);
		up.add(msg('nova', 'Done.'), 1);
		quiet(up, 0);
		up.heard(1, 10);
		expect(up.clear().sort()).toEqual(['home', 'nova']);
		expect(up.clear()).toEqual([]);
	});

	it('leaves the rest to another device', () => {
		const up = new SpeakUp();
		up.add(msg('home', 'One. Two.', { urgent: true }), 0);
		quiet(up, 0);
		up.heard(1, 10);
		expect(up.leave()).toEqual([{ id: 'home:0', session: 'home', text: 'Two.', urgent: true }]);
		expect(up.clear()).toEqual([]);
	});

	it('says one sentence at a time', () => {
		expect(sentences('Build 0.36.0 is out. May I?\nThanks')).toEqual(['Build 0.36.0 is out.', 'May I?', 'Thanks']);
	});
});
