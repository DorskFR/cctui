// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it } from 'vitest';
import { auth } from '#lib/auth.svelte.ts';
import { suggestionOn } from '#lib/denyRules.ts';
import { settings } from '#lib/settings.svelte.ts';
import DenyRulesEditor from './DenyRulesEditor.svelte';

const PUBLISH = 'Bash(npm publish *)';

let comp: ReturnType<typeof mount>;
beforeEach(() => {
	auth.isAuthed = false;
	settings.setDenyRules([]);
	comp = mount(DenyRulesEditor, { target: document.body });
	flushSync();
});
afterEach(() => {
	unmount(comp);
	document.body.innerHTML = '';
	localStorage.clear();
});

const switches = () => [
	...document.querySelectorAll<HTMLElement>('input[type="checkbox"], [role="switch"]')
];
function type(text: string) {
	const box = document.querySelector<HTMLInputElement>('input[placeholder]')!;
	box.value = text;
	box.dispatchEvent(new Event('input', { bubbles: true }));
	flushSync();
	box.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
	flushSync();
}

it('offers the suggestions switched off', () => {
	expect(switches()).toHaveLength(3);
	expect(settings.denyRules).toEqual([]);
	switches()[0].click();
	flushSync();
	expect(suggestionOn(settings.denyRules, 'aws')).toBe(true);
	expect(suggestionOn(settings.denyRules, 'ssh')).toBe(false);
});

it('adds an own rule by keyboard, switches it off and removes it', () => {
	type(PUBLISH);
	expect(settings.denyRules).toEqual([{ rule: PUBLISH, on: true }]);
	const row = document.querySelector<HTMLElement>('[data-deny-rule]')!;
	row.querySelector<HTMLElement>('input, [role="switch"]')!.click();
	flushSync();
	expect(settings.denyRules).toEqual([{ rule: PUBLISH, on: false }]);
	row.querySelector<HTMLElement>('button[aria-label*="npm"]:not([role="switch"])')!.click();
	flushSync();
	expect(settings.denyRules).toEqual([]);
});

it('does not take what Claude Code cannot read', () => {
	type('npm publish');
	expect(settings.denyRules).toEqual([]);
	expect(document.querySelector('[data-deny-wrong]')).not.toBeNull();
});
