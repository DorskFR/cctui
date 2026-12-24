import { describe, expect, it } from 'vitest';
import {
	SUGGESTIONS,
	SUGGESTION_IDS,
	activeCount,
	addRule,
	clampDenyRules,
	isDenyRule,
	ownRules,
	setRule,
	setSuggestion,
	suggestionOn
} from './denyRules';

const PUBLISH = 'Bash(npm publish *)';

/** `Bash(...)` matching as Claude Code's permission docs describe it. */
const denies = (rule: string, command: string) => {
	const what = rule.slice('Bash('.length, -1);
	const re = what.replace(/[.+?^${}()|[\]\\]/g, '\\$&').replace(/\*/g, '.*');
	return new RegExp(`^${re}$`).test(command);
};

describe('deny rules', () => {
	it('are none for a user who saved none', () => {
		for (const raw of [undefined, null, 'x', {}, [null, { rule: ' ' }, { on: true }]]) {
			expect(clampDenyRules(raw)).toEqual([]);
		}
		expect(clampDenyRules([{ rule: ` ${PUBLISH} `, on: 'yes' }])).toEqual([{ rule: PUBLISH, on: false }]);
		for (const id of SUGGESTION_IDS) expect(suggestionOn([], id)).toBe(false);
	});

	it('take a suggestion as one entry beside the own ones', () => {
		const own = addRule([], PUBLISH);
		const both = setSuggestion(own, 'force_push', true);
		expect(suggestionOn(both, 'force_push')).toBe(true);
		expect(ownRules(both)).toEqual(own);
		expect(activeCount(both)).toBe(2);
		expect(setSuggestion(both, 'force_push', false)).toEqual(own);
		expect(activeCount(setRule(own, PUBLISH, false))).toBe(0);
	});

	it('switch an entry on instead of adding it twice', () => {
		expect(addRule([{ rule: PUBLISH, on: false }], PUBLISH)).toEqual([{ rule: PUBLISH, on: true }]);
	});

	it('hold every force push but the one with a lease', () => {
		const denied = (c: string) => SUGGESTIONS.force_push.some((r) => denies(r, c));
		for (const c of [
			'git push --force',
			'git push -f origin main',
			'git push origin main --force',
			'git push origin +main'
		])
			expect(denied(c), c).toBe(true);
		for (const c of [
			'git push',
			'git push origin main',
			'git push --force-with-lease',
			'git push origin x --force-with-lease'
		])
			expect(denied(c), c).toBe(false);
	});

	it('are checked as the server checks them', () => {
		const good = [...Object.values(SUGGESTIONS).flat(), 'Bash', 'Bash(npm:*)', 'mcp__github__delete_repo'];
		for (const rule of good) expect(isDenyRule(rule), rule).toBe(true);
		for (const rule of ['', 'npm publish', 'bash(npm)', 'Bash()', 'Bash( )', 'Bash(npm', 'Bash(a:* b)', 'Bash(a) x'])
			expect(isDenyRule(rule), rule).toBe(false);
	});
});
