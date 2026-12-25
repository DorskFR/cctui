import { describe, expect, it } from 'vitest';
import { compact, fishPath, machineInitial, modelAbbrev, modelFamily, modelShort, usd } from './format';

describe('compact', () => {
	it('leaves counts below 1000 alone', () => {
		expect(compact(999)).toBe('999');
	});

	it('formats thousands', () => {
		expect(compact(1000)).toBe('1.0k');
		expect(compact(9_999)).toBe('10.0k');
		expect(compact(999_499)).toBe('999k');
	});

	it('promotes as soon as the k tier would round to 1000', () => {
		expect(compact(999_500)).toBe('1.0M');
		expect(compact(999_949)).toBe('1.0M');
	});

	it('promotes instead of showing 1000 in a unit', () => {
		expect(compact(999_950)).toBe('1.0M');
		expect(compact(999_950_000)).toBe('1.0B');
	});

	it('formats millions and billions', () => {
		expect(compact(1_000_000)).toBe('1.0M');
		expect(compact(999_949_999)).toBe('999.9M');
		expect(compact(1_004_100_000)).toBe('1.0B');
		expect(compact(12_345_678_901)).toBe('12.3B');
	});
});

describe('modelShort', () => {
	it('drops the vendor prefix', () => {
		expect(modelShort('claude-opus-4-8')).toBe('opus-4-8');
		expect(modelShort('gpt-5-codex')).toBe('gpt-5-codex');
	});

	it('keeps only the leaf of a path-qualified provider id', () => {
		expect(modelShort('fireworks-ai/accounts/fireworks/models/kimi-k3')).toBe('kimi-k3');
		expect(modelShort('accounts/fireworks/models/kimi-k3')).toBe('kimi-k3');
	});

	it('survives a trailing slash', () => {
		expect(modelShort('fireworks-ai/')).toBe('fireworks-ai');
	});
});

describe('modelFamily', () => {
	it('reduces a qualified id to its family word', () => {
		expect(modelFamily('fireworks-ai/accounts/fireworks/models/kimi-k3')).toBe('kimi');
		expect(modelFamily('claude-opus-4-8')).toBe('opus');
	});
});

describe('modelAbbrev', () => {
	it('abbreviates the Claude families', () => {
		expect(modelAbbrev('claude-opus-4-8')).toBe('Op.');
		expect(modelAbbrev('claude-sonnet-5')).toBe('Son.');
		expect(modelAbbrev('claude-fable-5-1')).toBe('Fa.');
		expect(modelAbbrev('claude-haiku-4-5-20251001')).toBe('Ha.');
	});

	it('tells the Codex codenames apart, where the family word cannot', () => {
		expect(modelFamily('gpt-5.6-sol')).toBe('gpt');
		expect(modelFamily('gpt-5.6-terra')).toBe('gpt');
		expect(modelAbbrev('gpt-5.6-sol')).toBe('Sol.');
		expect(modelAbbrev('gpt-5.6-terra')).toBe('Te.');
		expect(modelAbbrev('gpt-5.6-luna')).toBe('Lu.');
		expect(modelAbbrev('gpt-6-astra')).toBe('As.');
	});

	it('spends a third letter only where two would collide', () => {
		expect(modelAbbrev('claude-sonnet-5')).not.toBe(modelAbbrev('gpt-5.6-sol'));
		for (const id of ['claude-opus-4-8', 'claude-fable-5-1', 'gpt-5.6-terra', 'gpt-6-astra']) {
			expect(modelAbbrev(id)).toHaveLength(3);
		}
	});

	it('does not read a codename out of the middle of a word', () => {
		expect(modelAbbrev('gpt-5-solaris-preview')).toBe('GPT');
		expect(modelAbbrev('claude-opus-4-8-consolidated')).toBe('Op.');
	});

	it('falls back to the first two letters of an unknown engine', () => {
		expect(modelAbbrev('fireworks-ai/accounts/fireworks/models/kimi-k3')).toBe('Ki.');
	});
});

describe('machineInitial', () => {
	it('keeps the trailing number, so a numbered fleet stays distinguishable', () => {
		expect(machineInitial('workstation-01')).toBe('W1');
		expect(machineInitial('ci-runner-02')).toBe('C2');
		expect(machineInitial('ci-runner-11')).toBe('C11');
		expect(machineInitial('dev1')).toBe('D1');
	});

	it('is a single letter when there is no number to keep', () => {
		expect(machineInitial('nanachi')).toBe('N');
		expect(machineInitial('build farm')).toBe('B');
	});

	it('survives the id fallback and an empty name', () => {
		expect(machineInitial('a0000000')).toBe('A0');
		expect(machineInitial('')).toBe('?');
	});
});

describe('usd', () => {
	it('keeps sub-cent spend visible', () => {
		expect(usd(0.0031)).toBe('$0.0031');
	});

	it('renders ordinary amounts to the cent', () => {
		expect(usd(0.71)).toBe('$0.71');
		expect(usd(12)).toBe('$12.00');
	});

	it('drops cents once the amount is large', () => {
		expect(usd(1234.56)).toBe('$1235');
	});

	it('floors at zero for missing or negative input', () => {
		expect(usd(0)).toBe('$0.00');
		expect(usd(Number.NaN)).toBe('$0.00');
	});
});

describe('fishPath', () => {
	it('folds a macOS home into ~ and shortens the middle segments', () => {
		expect(fishPath('/Users/dorsk/Documents/Dev/Base/project')).toBe('~/D/D/B/project');
	});

	it('folds a Linux home into ~ and keeps two characters of a dot segment', () => {
		expect(fishPath('/home/dorsk/.config/cctui')).toBe('~/.c/cctui');
	});

	it('shows the home itself as ~', () => {
		expect(fishPath('/home/dorsk')).toBe('~');
		expect(fishPath('/Users/dorsk/')).toBe('~');
	});

	it('shortens a non-home absolute path', () => {
		expect(fishPath('/srv/data/x')).toBe('/s/d/x');
	});

	it('does not treat a lookalike as a home', () => {
		expect(fishPath('/homework/a/b')).toBe('/h/a/b');
		expect(fishPath('/home')).toBe('/home');
	});

	it('leaves the root alone', () => {
		expect(fishPath('/')).toBe('/');
	});

	it('ignores a trailing slash', () => {
		expect(fishPath('/srv/data/x/')).toBe('/s/d/x');
	});

	it('keeps a single segment whole', () => {
		expect(fishPath('/srv')).toBe('/srv');
		expect(fishPath('project')).toBe('project');
	});

	it('keeps glob segments whole so patterns stay readable', () => {
		expect(fishPath('/home/dorsk/Documents/*/src')).toBe('~/D/*/src');
		expect(fishPath('/srv/{a,b}/data/x')).toBe('/s/{a,b}/d/x');
	});

	it('cuts on characters, not UTF-16 units', () => {
		expect(fishPath('/srv/😀dir/x')).toBe('/s/😀/x');
	});
});
