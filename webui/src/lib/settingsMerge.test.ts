import { describe, expect, it } from 'vitest';
import { mergeEdits } from './settingsMerge';

const macro = (id: string, title = id) => ({ id, title, prompt: 'p' });

describe('mergeEdits', () => {
	it('keeps a macro added on each of two devices', () => {
		const base = { macros: { enabled: true, items: [macro('a')] } };
		const here = { macros: { enabled: true, items: [macro('a'), macro('desk')] } };
		const there = { macros: { enabled: true, items: [macro('a'), macro('phone')] } };
		expect(mergeEdits(base, here, there)).toEqual({
			macros: { enabled: true, items: [macro('a'), macro('phone'), macro('desk')] }
		});
	});

	it('carries over what was removed and changed here, and leaves the rest as it is there', () => {
		const base = [macro('a'), macro('b'), macro('c')];
		const here = [macro('a', 'mine'), macro('c')];
		const there = [macro('a'), macro('b'), macro('c', 'theirs')];
		expect(mergeEdits(base, here, there)).toEqual([macro('a', 'mine'), macro('c', 'theirs')]);
	});

	it('knows deny rules by their rule and patterns by what they match', () => {
		const rule = (r: string, on = true) => ({ rule: r, on });
		expect(mergeEdits([rule('x')], [rule('x', false)], [rule('x'), rule('y')])).toEqual([rule('x', false), rule('y')]);
		const pattern = (regex: string) => ({ name: 'custom', regex, enabled: true });
		expect(mergeEdits([], [pattern('n1')], [pattern('n2')])).toEqual([pattern('n2'), pattern('n1')]);
	});

	it('merges the fields of a section one by one', () => {
		const base = { voice: { mode: 'off', speed: 1 }, theme: 'dark' };
		const merged = mergeEdits(base, { voice: { mode: 'live', speed: 1 }, theme: 'dark' }, { voice: { mode: 'off', speed: 2 }, theme: 'light' });
		expect(merged).toEqual({ voice: { mode: 'live', speed: 2 }, theme: 'light' });
	});

	it('takes a list without names whole, and a new order made here', () => {
		expect(mergeEdits(['a'], ['a', 'b'], ['c'])).toEqual(['a', 'b']);
		const [a, b] = [macro('a'), macro('b')];
		expect(mergeEdits([a, b], [b, a], [a, b])).toEqual([b, a]);
	});

	it('entries that match the same are not guessed apart', () => {
		const p = (regex: string) => ({ name: '', regex });
		expect(mergeEdits([p('1')], [p('1'), p('1')], [p('3')])).toEqual([p('1'), p('1')]);
	});
});
