// @vitest-environment happy-dom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { SessionListItem } from '@bindings/SessionListItem';
import type { VoiceOverride } from '@bindings/VoiceOverride';
import { mergeVoice, settings } from '#lib/settings.svelte.ts';
import { SessionVoices } from './sessionVoices.svelte';

const over = (voice: string | null, speed: number | null = null): VoiceOverride => ({ voice, speed });
const row = (id: string, voice_override?: VoiceOverride) => ({ id, voice_override }) as SessionListItem;

let voices: SessionVoices;
beforeEach(() => {
	voices = new SessionVoices();
	voices.instance = 'harper';
	settings.setVoice({ voice: '', speed: 1, speeds: {}, sessions: [] });
});

describe('what a session speaks with', () => {
	it.each([
		['nothing picked', undefined, '', {}, undefined, 1.25],
		["the instance voice's speed", undefined, '', { harper: 2 }, undefined, 2],
		["the user's voice", undefined, 'ryan', { ryan: 1.5, harper: 2 }, 'ryan', 1.5],
		["the session's voice", over('juno'), 'ryan', { ryan: 1.5 }, 'juno', 1.25],
		["the session's voice at that voice's speed", over('juno'), 'ryan', { juno: 0.75 }, 'juno', 0.75],
		["the session's speed over all", over('juno', 4), 'ryan', { juno: 0.75 }, 'juno', 4],
		['a speed alone', over(null, 0.75), 'ryan', { ryan: 1.5 }, 'ryan', 0.75]
	] as const)('%s', (_, own, voice, speeds, wantVoice, wantSpeed) => {
		settings.setVoice({ voice, speeds: { ...speeds }, speed: 1.25 });
		voices.open = [row('a', own), row('b')];
		expect(voices.voice('a') || undefined).toBe(wantVoice);
		expect(voices.speed('a')).toBe(wantSpeed);
	});

	it('takes the speed of the voice a line really has', () => {
		settings.setVoice({ speeds: { juno: 1.5 } });
		expect(voices.speed('a', null, 'juno')).toBe(1.5);
	});

	it('keeps the voice it was named with until another is picked', async () => {
		settings.setVoice({ sessions: [{ id: 'a', name: 'Work', color: 1, voice: 'juno' }] });
		expect(voices.own('a')).toBe('juno');
		await voices.pick('a', over(null), async () => {});
		expect(voices.own('a'), "the user's again").toBeUndefined();
		expect(settings.voice.sessions).toEqual([{ id: 'a', name: 'Work', color: 1 }]);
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

it('stored speeds keep only what can be played', () => {
	const speeds = { juno: 1.5, ryan: 9, harper: 'fast', ' ': 1 } as unknown as Record<string, number>;
	expect(mergeVoice({ speeds }).speeds).toEqual({ juno: 1.5 });
	expect(mergeVoice(undefined).speeds).toEqual({});
});
