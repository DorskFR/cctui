import { describe, expect, it } from 'vitest';
import type { ToolPolicy } from '@bindings/ToolPolicy';
import { guardRuleCount, hookCount, modelSummary, subPageOpen } from './summary.logic';

const policy = (over: Partial<ToolPolicy>) =>
	({ terms: [], patterns: [], protected_owners: [], exempt_roots: [], ...over }) as unknown as ToolPolicy;

describe('modelSummary', () => {
	it('prefers alias names', () => {
		expect(
			modelSummary({ model_aliases: { fast: 'x', deep: 'y' }, models: [{ model: 'm1' }] } as never)
		).toBe('fast, deep');
	});

	it('falls back to model labels, then codes', () => {
		expect(
			modelSummary({ model_aliases: null, models: [{ model: 'm1', label: 'One' }, { model: 'm2' }] } as never)
		).toBe('One, m2');
	});

	it('is empty when nothing is configured', () => {
		expect(modelSummary({ model_aliases: null, models: null } as never)).toBe('');
	});
});

describe('guardRuleCount', () => {
	it('counts the rules that block, not the exempt roots', () => {
		expect(guardRuleCount(policy({ terms: ['a'], patterns: ['b', 'c'], exempt_roots: ['/x'] }))).toBe(3);
	});

	it('is zero before the policy loads', () => {
		expect(guardRuleCount(undefined)).toBe(0);
	});
});

describe('hookCount', () => {
	it('counts the hooks the route returns with the policy', () => {
		expect(hookCount({ ...policy({}), hooks: [{}, {}] } as unknown as ToolPolicy)).toBe(2);
	});

	it('is zero before the policy loads', () => {
		expect(hookCount(undefined)).toBe(0);
	});
});

describe('subPageOpen', () => {
	const owner = { owned: true, managed: false, tokens: true };

	it('opens every section to the owner of an unmanaged account', () => {
		for (const sub of ['env', 'guard', 'hooks', 'tokens'] as const) expect(subPageOpen(sub, owner)).toBe(true);
	});

	it('opens nothing to someone who does not own the account', () => {
		for (const sub of ['env', 'guard', 'hooks', 'tokens'] as const)
			expect(subPageOpen(sub, { ...owner, owned: false })).toBe(false);
	});

	it('keeps only the environment on a managed account', () => {
		const managed = { ...owner, managed: true };
		expect(subPageOpen('env', managed)).toBe(true);
		expect(subPageOpen('guard', managed)).toBe(false);
		expect(subPageOpen('hooks', managed)).toBe(false);
		expect(subPageOpen('tokens', managed)).toBe(false);
	});

	it('hides service tokens while the feature is off', () => {
		expect(subPageOpen('tokens', { ...owner, tokens: false })).toBe(false);
	});
});
