import { describe, expect, it } from 'vitest';
import {
	classifiesAllShell,
	parseRules,
	readList,
	setClassifyAllShell,
	writeList
} from './auto-mode.logic';

describe('auto mode rules', () => {
	it('keeps the built-in rules when a first rule is added', () => {
		expect(readList({}, 'allow')).toEqual({ rules: [], defaults: true });
		const s = writeList({ editorMode: 'vim' }, 'allow', { rules: ['Push to acme'], defaults: true });
		expect(s).toEqual({ editorMode: 'vim', autoMode: { allow: ['$defaults', 'Push to acme'] } });
		expect(readList(s, 'allow')).toEqual({ rules: ['Push to acme'], defaults: true });
	});

	it('drops the built-in rules only when asked to', () => {
		const s = writeList({}, 'hard_deny', { rules: ['Never deploy'], defaults: false });
		expect(s).toEqual({ autoMode: { hard_deny: ['Never deploy'] } });
		expect(readList(s, 'hard_deny').defaults).toBe(false);
		const none = writeList({}, 'allow', { rules: [], defaults: false });
		expect(none).toEqual({ autoMode: { allow: [] } });
	});

	it('leaves the built-in rules where they stood', () => {
		const s = { autoMode: { allow: ['first', '$defaults', 'last'] } };
		const next = writeList(s, 'allow', { rules: ['first', 'last', 'new'], defaults: true });
		expect(next).toEqual({ autoMode: { allow: ['first', '$defaults', 'last', 'new'] } });
	});

	it('removes the key once nothing differs from Claude Code', () => {
		const s = { autoMode: { allow: ['$defaults', 'a'] } };
		expect(writeList(s, 'allow', { rules: [], defaults: true })).toEqual({});
	});

	it('reads one rule per line and never `$defaults` as a rule', () => {
		expect(parseRules(' one \n\n$defaults\ntwo\n')).toEqual(['one', 'two']);
	});

	it('switches the shell option without touching the lists', () => {
		const on = setClassifyAllShell({ autoMode: { allow: ['$defaults', 'a'] } }, true);
		expect(classifiesAllShell(on)).toBe(true);
		expect(setClassifyAllShell(on, false)).toEqual({ autoMode: { allow: ['$defaults', 'a'] } });
	});
});
