import { describe, expect, it } from 'vitest';
import type { SessionListItem } from '@bindings/SessionListItem';
import { matchesStartedBy, parseStartedBy } from '../routes/sessions/sessions.logic';
import { presetRunOf, presetRunTitle } from './presetRun';

const session = (metadata: unknown) => ({ metadata }) as SessionListItem;
const nightly = session({ preset_run: { preset_id: 'p1', name: 'nightly', trigger: 'cron' } });

describe('preset runs', () => {
	it('names the schedule and what set it off', () => {
		const run = presetRunOf(nightly);
		expect(run && presetRunTitle(run)).toBe('Started by schedule nightly (on time)');
		const old = presetRunOf(session({ preset_run: { name: '', trigger: 'inbox' } }));
		expect(old && presetRunTitle(old)).toBe('Started by a schedule');
	});

	it('is absent on a session a person started and on a foreign shape', () => {
		for (const metadata of [null, {}, [], 'x', { preset_run: null }, { preset_run: 'x' }])
			expect(presetRunOf(session(metadata))).toBeNull();
	});

	it('splits the list into mine and scheduled', () => {
		const mine = session({});
		expect([nightly, mine].map((s) => matchesStartedBy(s, 'all'))).toEqual([true, true]);
		expect([nightly, mine].map((s) => matchesStartedBy(s, 'mine'))).toEqual([false, true]);
		expect([nightly, mine].map((s) => matchesStartedBy(s, 'scheduled'))).toEqual([true, false]);
	});

	it('starts on everyone, whatever was stored', () => {
		expect([null, '', 'bogus', 'mine'].map(parseStartedBy)).toEqual(['all', 'all', 'all', 'mine']);
	});
});
