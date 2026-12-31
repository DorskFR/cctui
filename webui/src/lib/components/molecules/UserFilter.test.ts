// @vitest-environment happy-dom
import { afterEach, expect, it } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { UserRow } from '@bindings/UserRow';
import UserFilter from './UserFilter.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const users = [
	{ id: 'b', name: 'alice' },
	{ id: 'a', name: 'bob' }
] as UserRow[];

it('selects several users, names the choice, and goes back to all', () => {
	let selected: string[] = [];
	comp = mount(UserFilter, {
		target: document.body,
		props: {
			users,
			get selected() {
				return selected;
			},
			set selected(v: string[]) {
				selected = v;
			}
		}
	});
	flushSync();
	const trigger = document.querySelector<HTMLElement>('button')!;
	expect(trigger.textContent).toContain('All users');
	trigger.click();
	flushSync();
	const pick = (name: string) => {
		const row = [...document.querySelectorAll<HTMLElement>('[role="menuitemcheckbox"]')].find(
			(el) => el.textContent?.trim() === name
		);
		if (!row) throw new Error(`no row ${name}`);
		row.click();
		flushSync();
	};
	pick('alice');
	expect(selected).toEqual(['b']);
	pick('bob');
	expect(selected).toEqual(['a', 'b']);
	pick('alice');
	expect(selected).toEqual(['a']);
	pick('All users');
	expect(selected).toEqual([]);
});
