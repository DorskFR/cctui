import { describe, expect, it } from 'vitest';
import { answersChildren, clampAgentAnswers } from './agentAnswers';

describe('answers a parent may give', () => {
	it('are off unless a stored value says exactly true', () => {
		for (const raw of [undefined, null, 'yes', {}, { permission: 1, trust: 'true' }]) {
			expect(clampAgentAnswers(raw)).toEqual({ permission: false, trust: false });
		}
		expect(clampAgentAnswers({ permission: true })).toEqual({ permission: true, trust: false });
	});

	it('need the grant of the session itself', () => {
		expect(answersChildren({ metadata: { answers_children: true } })).toBe(true);
		expect(answersChildren({ metadata: { answers_children: 'true' } })).toBe(false);
		expect(answersChildren({ metadata: null })).toBe(false);
	});
});
