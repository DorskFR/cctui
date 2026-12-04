import { describe, expect, it } from 'vitest';
import { emptyMatch, newContextItem, RULE_BODY_MAX } from './context.logic';
import { ALL, MINE, targetsOf } from './coverage.logic';
import { isEnforced, setEnforced, setReach, toggleTarget } from './targets.logic';

describe('toggleTarget', () => {
	it('picking a group or machine leaves the built-in state', () => {
		const m = toggleTarget(emptyMatch(), 'g-workers', 'group');
		expect(targetsOf(m)).toEqual(['g-workers']);
		const both = toggleTarget(m, 'box-a', 'machine');
		expect(targetsOf(both)).toEqual(['g-workers', 'box-a']);
	});

	it('clearing every specific target returns to the built-in of the current reach', () => {
		const wide = { ...emptyMatch(), reach: 'all_users' as const, machines: ['bob-pc'] };
		expect(targetsOf(toggleTarget(wide, 'bob-pc', 'machine'))).toEqual([ALL]);
		const mine = { ...emptyMatch(), groups: ['g-workers'] };
		expect(targetsOf(toggleTarget(mine, 'g-workers', 'group'))).toEqual([MINE]);
	});

	it('picking a built-in sets its reach and drops the narrower picks', () => {
		const narrowed = { ...emptyMatch(), groups: ['g'], machines: ['m'], paths: ['/home/alice'] };
		expect(toggleTarget(narrowed, ALL, 'builtin')).toMatchObject({
			reach: 'all_users',
			groups: [],
			machines: [],
			paths: ['/home/alice']
		});
		expect(toggleTarget({ ...narrowed, reach: 'all_users' }, MINE, 'builtin').reach).toBe('owner');
	});

	it('never carries the resolved members', () => {
		const m = toggleTarget({ ...emptyMatch(), group_machines: ['x'] }, 'g', 'group');
		expect(m).not.toHaveProperty('group_machines');
	});
});

describe('setReach', () => {
	it('keeps the picks', () => {
		expect(setReach({ ...emptyMatch(), machines: ['m'] }, 'all_users')).toMatchObject({
			reach: 'all_users',
			machines: ['m']
		});
	});
});

describe('setEnforced', () => {
	const memory = { ...newContextItem('memory'), name: 'n', title: 't', body: 'short' };

	it('flips a memory to a rule and back', () => {
		const on = setEnforced(memory, true);
		expect(on).toEqual({ ok: true, spec: { ...memory, kind: 'rule' } });
		if (on.ok) {
			expect(isEnforced(on.spec)).toBe(true);
			expect(setEnforced(on.spec, false)).toEqual({ ok: true, spec: memory });
		}
	});

	it('refuses to enforce a body over the rule cap', () => {
		expect(setEnforced({ ...memory, body: 'x'.repeat(RULE_BODY_MAX + 1) }, true)).toEqual({
			ok: false,
			reason: 'body_size'
		});
		expect(setEnforced({ ...memory, kind: 'rule', body: 'x'.repeat(RULE_BODY_MAX + 1) }, false).ok).toBe(true);
	});

	it('has no Enforced flag for a prompt', () => {
		expect(setEnforced({ ...memory, kind: 'prompt' }, true)).toEqual({ ok: false, reason: 'prompt' });
	});
});
