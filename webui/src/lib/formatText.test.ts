import { afterEach, describe, expect, it, vi } from 'vitest';
import { applyFormat, formatChord, formatsAt, type Edit, type Format } from './formatText';

/** `‹` and `›` mark the selection. */
const read = (s: string): [string, number, number] => [s.replace(/[‹›]/g, ''), s.indexOf('‹'), s.indexOf('›') - 1];
const show = (e: Edit) =>
	`${e.text.slice(0, e.selStart)}‹${e.text.slice(e.selStart, e.selEnd)}›${e.text.slice(e.selEnd)}`;
const press = (kind: Format, s: string) => show(applyFormat(kind, ...read(s)));

describe('applyFormat', () => {
	it.each<[Format, string, string]>([
		['bold', 'a ‹foo› b', 'a **‹foo›** b'],
		['italic', 'a ‹foo› b', 'a _‹foo›_ b'],
		['strike', 'a ‹foo› b', 'a ~~‹foo›~~ b'],
		['code', 'a ‹foo› b', 'a `‹foo›` b'],
		['italic', '**‹foo›**', '_**‹foo›**_'],
		['bold', '`‹foo›`', '**`‹foo›`**'],
		['code', '**‹foo›**', '**`‹foo›`**'],
		['bold', '_foo ‹bar›_', '_foo **‹bar›**_'],
		['bold', '‹one\n\ntwo›', '**‹one**\n\n**two›**'],
		['italic', '‹- one\n  2. two›', '- _‹one_\n  2. _two›_'],
		['code', 'x\n‹a\nb›\ny', 'x\n```\n‹a\nb›\n```\ny'],
		['quote', '‹a\nb›', '‹> a\n> b›'],
		['bullets', 'x\na‹\nb›', 'x\n‹- a\n- b›'],
		['numbers', '‹a\n\nb›', '‹1. a\n\n2. b›']
	])('%s: %j, and back', (kind, before, after) => {
		expect(press(kind, before)).toBe(after);
		const [text] = read(before);
		expect(read(press(kind, after))[0]).toBe(text);
		expect(formatsAt(...read(after)).has(kind)).toBe(true);
		expect(formatsAt(...read(before)).has(kind)).toBe(false);
	});

	it('keeps spaces at the ends outside', () => {
		expect(press('bold', 'a‹ foo ›b')).toBe('a **‹foo›** b');
	});

	it('takes the marks away whether they are selected or not', () => {
		for (const s of ['‹**foo**›', '**‹foo›**', '__‹foo›__', '*‹foo›*']) expect(press('bold', s)).toBe('‹foo›');
		expect(press('bold', '**foo ‹bar› baz**')).toBe('‹foo bar baz›');
	});

	it('takes in what was bold already', () => {
		expect(press('bold', '‹a **b** c›')).toBe('**‹a b c›**');
	});

	it('formats every line when only some are', () => {
		expect(press('bold', '‹**a**\nb›')).toBe('**‹a**\n**b›**');
	});

	it('widens to the word, inside which a mark means nothing', () => {
		expect(press('bold', 'f‹o›o')).toBe('**‹foo›**');
		expect(press('bold', 'これは‹重要›です')).toBe('これは**‹重要›**です');
	});

	it('turns one kind of list into the other', () => {
		expect(press('bullets', '‹1. a\n2. b›')).toBe('‹- a\n- b›');
	});

	it('changes nothing in a selection of spaces', () => {
		expect(press('bold', 'a‹  ›b')).toBe('a‹  ›b');
	});
});

describe('formatChord', () => {
	afterEach(() => vi.unstubAllGlobals());
	const key = (k: string, mods: Partial<KeyboardEvent> = {}) =>
		formatChord({ key: k, ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, ...mods } as KeyboardEvent);
	const on = (platform: string) => vi.stubGlobal('navigator', { platform, userAgent: '' });

	it('takes Ctrl off a Mac, ⌘ on one', () => {
		on('Linux x86_64');
		expect(key('b', { ctrlKey: true })).toBe('bold');
		expect(key('i', { ctrlKey: true })).toBe('italic');
		expect(key('X', { ctrlKey: true, shiftKey: true })).toBe('strike');
		expect(key('b', { metaKey: true })).toBeNull();
		on('MacIntel');
		expect(key('b', { metaKey: true })).toBe('bold');
		expect(key('b', { ctrlKey: true })).toBeNull();
	});

	it('leaves everything else', () => {
		on('Linux x86_64');
		for (const [k, mods] of [
			['b', {}],
			['x', { ctrlKey: true }],
			['b', { ctrlKey: true, shiftKey: true }],
			['i', { ctrlKey: true, altKey: true }]
		] as const)
			expect(key(k, mods)).toBeNull();
	});
});
