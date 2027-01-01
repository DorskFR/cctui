// @vitest-environment happy-dom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { VoiceOverride } from '@bindings/VoiceOverride';
import { settings } from '#lib/settings.svelte.ts';
import { SessionVoices } from './sessionVoices.svelte';

const over = (voice: string | null, speed: number | null = null): VoiceOverride => ({ voice, speed });
const row = (id: string, voice_override?: VoiceOverride) => ({ id, voice_override }) as SessionListItem;

let voices: SessionVoices;
beforeEach(() => {
	voices = new SessionVoices();
	settings.setVoice({ voice: '', speed: 1, sessions: [], folders: {} });
});

describe('what a session speaks with', () => {
	it.each([
		['nothing picked', undefined, '', undefined, 1.25],
		["the user's voice", undefined, 'ryan', 'ryan', 1.25],
		["the session's voice", over('juno'), 'ryan', 'juno', 1.25],
		["the session's voice and speed", over('juno', 4), 'ryan', 'juno', 4],
		['a speed alone', over(null, 0.75), 'ryan', 'ryan', 0.75]
	] as const)('%s', (_, own, voice, wantVoice, wantSpeed) => {
		settings.setVoice({ voice, speed: 1.25 });
		voices.open = [row('a', own), row('b')];
		expect(voices.voice('a') || undefined).toBe(wantVoice);
		expect(voices.speed('a')).toBe(wantSpeed);
	});

	it('keeps the voice it was named with until another is picked', async () => {
		settings.setVoice({ sessions: [{ id: 'a', name: 'Work', color: 1, voice: 'juno' }] });
		expect(voices.own('a')).toBe('juno');
		await voices.pick('a', over(null), async () => {});
		expect(voices.own('a'), "the user's again").toBeUndefined();
		expect(settings.voice.sessions).toEqual([{ id: 'a', name: 'Work', color: 1 }]);
	});
});

describe('the last pick of a folder', () => {
	const at = (id: string, dir: string, own?: VoiceOverride) =>
		({ id, machine_id: 'm', working_dir: dir, voice_override: own }) as SessionListItem;
	const call = (id: string) => ({ id, name: id, color: 0 });

	it('is what a session there starts with that never picked one', () => {
		voices.open = [at('a', '/w', over('juno')), at('new', '/w'), at('other', '/x')];
		voices.keepForFolder('a', over('alfie', 1.25));
		expect(voices.resolve('new')).toEqual({ voice: 'alfie', speed: 1.25, from: 'folder' });
		expect(voices.speed('new')).toBe(1.25);
		expect(voices.resolve('a').voice, 'its own pick wins').toBe('juno');
		expect(voices.resolve('other').from).toBe('default');
	});

	it('the default picked is the default, for the session and for the folder', async () => {
		voices.open = [at('a', '/w', over('alfie', 1.25)), at('new', '/w')];
		voices.keepForFolder('a', over('alfie', 1.25));
		await voices.pick('a', over(null), async () => {
			voices.open = [at('a', '/w'), at('new', '/w')];
			expect(voices.resolve('a').from, 'while it is saved').toBe('default');
		});
		voices.keepForFolder('a', over(null));
		expect(voices.resolve('a').from).toBe('default');
		expect(voices.resolve('new').from).toBe('default');
	});

	it('does not change the voice of a session one is talking with', () => {
		voices.open = [at('a', '/w'), at('b', '/w')];
		settings.setVoice({ sessions: [call('b')] });
		voices.keepForFolder('a', over('alfie'));
		expect(voices.resolve('b').from).toBe('default');
	});

	it('survives being read again, without broken or endless entries', () => {
		const many = Object.fromEntries(Array.from({ length: 60 }, (_, i) => [`m:/${i}`, over('juno')]));
		settings.setVoice({ folders: { bad: { voice: ' ', speed: 0 }, ...many } });
		expect(Object.keys(settings.voice.folders)).toHaveLength(50);
		expect(settings.voice.folders).toHaveProperty('m:/59');
	});
});

describe('picking', () => {
	it('counts at once, and is dropped when it could not be saved', async () => {
		voices.open = [row('a', over('ryan'))];
		let refuse = () => {};
		const saved = voices.pick('a', over('juno'), () => new Promise((_, no) => (refuse = () => no(new Error('offline')))));
		expect(voices.voice('a')).toBe('juno');
		await vi.waitFor(() => expect(refuse).not.toThrow());
		await Promise.resolve();
		refuse();
		await expect(saved).rejects.toThrow('offline');
		expect(voices.voice('a')).toBe('ryan');
	});

	it('saves one after the other, so the last wins', async () => {
		const order: (string | null)[] = [];
		const save = async (o: VoiceOverride) => {
			await Promise.resolve();
			order.push(o.voice);
		};
		await Promise.all([voices.pick('a', over('juno'), save), voices.pick('a', over('ryan'), save)]);
		expect(order).toEqual(['juno', 'ryan']);
	});
});
