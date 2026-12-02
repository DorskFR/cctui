import { describe, expect, it } from 'vitest';
import {
	blankPack,
	formFromRules,
	incompletePacks,
	invalidIdentities,
	invalidLimits,
	parseLimit,
	parseList,
	rulesFromForm
} from './dispatchPolicy.logic';

describe('parseList', () => {
	it('splits on commas, spaces and newlines and dedups', () => {
		expect(parseList(' kube, local\nkube  docker,')).toEqual(['kube', 'local', 'docker']);
	});
	it('is empty for blank text', () => {
		expect(parseList('  \n ')).toEqual([]);
	});
});

describe('parseLimit', () => {
	it('keeps positive integers only', () => {
		expect(parseLimit('30')).toBe(30);
		expect(parseLimit(' 7 ')).toBe(7);
		for (const bad of ['', '0', '-1', '1.5', 'abc']) expect(parseLimit(bad)).toBeUndefined();
	});
});

describe('form round trip', () => {
	it('starts blank without a policy', () => {
		const form = formFromRules(null);
		expect(form.dispatchers).toBe('');
		expect(form.packs).toEqual([]);
		expect(rulesFromForm(form)).toEqual({
			dispatchers: [],
			profiles: [],
			adapters: [],
			models: [],
			identities: [],
			context_packs: [],
			max_timeout_minutes: undefined,
			max_concurrent: undefined,
			daily_cap: undefined
		});
	});

	it('maps every rule both ways and drops blank packs and unpinned fields', () => {
		const rules = {
			dispatchers: ['cctui-kube'],
			profiles: ['tonbo'],
			adapters: ['claude-code'],
			models: ['sonnet', 'haiku'],
			identities: ['acme', 'zephyr-2'],
			context_packs: [{ name: 'p', url: 'https://git/p.git', ref: 'main' }],
			max_timeout_minutes: 30,
			max_concurrent: 2,
			daily_cap: 50
		};
		const form = formFromRules(rules);
		expect(form.models).toBe('sonnet, haiku');
		expect(form.identities).toBe('acme, zephyr-2');
		expect(form.packs[0]).toEqual({ name: 'p', url: 'https://git/p.git', ref: 'main', subdir: '' });
		form.packs.push(blankPack());
		expect(rulesFromForm(form)).toEqual(rules);
	});

	it('flags a pack with a name but no url', () => {
		const form = formFromRules(null);
		form.packs.push({ ...blankPack(), name: 'p' });
		expect(incompletePacks(form)).toBe(true);
		form.packs[0].url = 'https://x';
		expect(incompletePacks(form)).toBe(false);
	});
});

describe('invalidLimits', () => {
	const form = (limits: Partial<Record<'maxTimeout' | 'maxConcurrent' | 'dailyCap', string>>) => ({
		...formFromRules(null),
		...limits
	});
	it('accepts positive integers', () => {
		expect(invalidLimits(form({ maxTimeout: '30', maxConcurrent: ' 2 ', dailyCap: '100' }))).toEqual([]);
	});
	it('treats blank as no limit', () => {
		expect(invalidLimits(form({ maxTimeout: '', maxConcurrent: '   ', dailyCap: '' }))).toEqual([]);
	});
	it.each(['10m', '1.5', '-3', '0', 'abc'])('flags %s in every limit field', (bad) => {
		expect(invalidLimits(form({ maxTimeout: bad }))).toEqual(['maxTimeout']);
		expect(invalidLimits(form({ maxConcurrent: bad }))).toEqual(['maxConcurrent']);
		expect(invalidLimits(form({ dailyCap: bad }))).toEqual(['dailyCap']);
	});
	it('lists every offending field', () => {
		expect(invalidLimits(form({ maxTimeout: '0', maxConcurrent: '4', dailyCap: '1.5' }))).toEqual([
			'maxTimeout',
			'dailyCap'
		]);
	});
});

describe('identities', () => {
	const form = (identities: string) => ({ ...formFromRules(null), identities });
	it('parses a comma or space separated list, deduped', () => {
		expect(rulesFromForm(form(' acme, zephyr-2 acme ')).identities).toEqual(['acme', 'zephyr-2']);
	});
	it('saves an empty list when blank', () => {
		expect(rulesFromForm(form('  ')).identities).toEqual([]);
		expect(invalidIdentities(form(''))).toEqual([]);
	});
	it('accepts identity slugs', () => {
		expect(invalidIdentities(form(`acme, zephyr-2, a, ${'x'.repeat(32)}`))).toEqual([]);
	});
	it('flags what the server refuses', () => {
		expect(invalidIdentities(form(`acme, Acme, a_b, acme/x, ${'x'.repeat(33)}`))).toEqual([
			'Acme',
			'a_b',
			'acme/x',
			'x'.repeat(33)
		]);
	});
});
