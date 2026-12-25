import { describe, expect, it } from 'vitest';
import {
	SUGGESTIONS,
} from './denyRules';

/** `Bash(...)` matching as Claude Code's permission docs describe it. */
const denies = (rule: string, command: string) => {
	const what = rule.slice('Bash('.length, -1);
	const re = what.replace(/[.+?^${}()|[\]\\]/g, '\\$&').replace(/\*/g, '.*');
	return new RegExp(`^${re}$`).test(command);
};

describe('deny rules', () => {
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

});
