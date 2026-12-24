import { expect, it } from 'vitest';
import type { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
import { liveColor, liveLabel } from './liveLabel';

const STATUS: [string, string, string][] = [
	['listening', 'Listening', 'var(--ok)'],
	['thinking', 'Thinking', 'var(--warn)'],
	['speaking', 'Speaking', 'var(--role-assistant)'],
	['warming', 'Warming up…', 'var(--warn)'],
	['reconnecting', 'Reconnecting…', 'var(--warn)'],
	['connecting', 'Connecting', 'var(--ok)'],
	['off', 'Connecting', 'var(--ok)']
];

// The bar says what the voice does. Only while it listens does it say why it may not hear: muted,
// then a microphone that is not there yet, then a pause; a microphone that does not answer turns it
// amber. Every status with every microphone, muted and paused or not.
it('says what live voice is doing', () => {
	const wrong: unknown[] = [];
	let cases = 0;
	for (const [status, label, color] of STATUS)
		for (const mic of [undefined, null, 'opening', 'unavailable'] as const)
			for (const muted of [true, false])
				for (const paused of [undefined, false, true]) {
					const voice = { status: status as LiveVoice['status'], mic, muted, paused };
					const deaf = [
						muted && 'Muted',
						mic === 'opening' && 'Starting microphone…',
						mic === 'unavailable' && 'Microphone not responding',
						paused && 'Paused'
					].find(Boolean);
					const listens = status === 'listening';
					const want = [listens && deaf ? deaf : label, listens && mic === 'unavailable' ? 'var(--warn)' : color];
					const got = [liveLabel(voice), liveColor(voice)];
					cases++;
					if (got.join() !== want.join()) wrong.push([voice, got, want]);
				}
	expect(wrong).toEqual([]);
	console.info(`akashi: {"cases": ${cases}, "complete": true}`);
});
