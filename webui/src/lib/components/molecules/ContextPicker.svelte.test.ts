// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it } from 'vitest';
import ContextPicker from './ContextPicker.svelte';
import type { Pickable } from './context.logic';

const item = (name: string, title: string, kind = 'memory'): Pickable => ({
	id: `id-${name}`,
	kind,
	name,
	title,
	tags: []
});
const items = [item('alpha', 'Alpha'), item('beta', 'Beta'), item('gamma', 'Gamma')];

let component: ReturnType<typeof mount> | undefined;
afterEach(async () => {
	if (component) await unmount(component);
	component = undefined;
	document.body.replaceChildren();
});

function render(initial: string[] = [], locked: string[] = [], list: Pickable[] = items) {
	const state = $state({ value: initial });
	component = mount(ContextPicker, {
		target: document.body,
		props: {
			items: list,
			locked,
			label: 'Context',
			get value() {
				return state.value;
			},
			set value(v: string[]) {
				state.value = v;
			}
		}
	});
	flushSync();
	return state;
}

const input = () => {
	const el = document.querySelector('input');
	if (!el) throw new Error('no input');
	return el;
};
function key(k: string) {
	input().dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }));
	flushSync();
}
const chips = () => document.querySelectorAll('[data-chip]').length;

describe('ContextPicker keyboard multi-pick', () => {
	it('picks several items without closing, and Backspace drops the last chip', () => {
		const state = render();
		input().focus();
		input().dispatchEvent(new FocusEvent('focus'));
		flushSync();
		expect(document.querySelector('[role="listbox"]')).not.toBeNull();

		key('ArrowDown');
		key('Enter');
		key('ArrowDown');
		key('Enter');
		expect(state.value).toEqual(['beta', 'gamma']);
		expect(chips()).toBe(2);
		expect(document.querySelector('[role="listbox"]')).not.toBeNull();

		key('Backspace');
		expect(state.value).toEqual(['beta']);
		expect(chips()).toBe(1);
	});

	it('marks picked rows and unpicks on a second Enter', () => {
		const state = render(['alpha']);
		input().dispatchEvent(new FocusEvent('focus'));
		flushSync();
		expect(document.querySelector('[data-option="alpha"]')?.textContent).toContain('✓');
		key('Enter');
		expect(state.value).toEqual([]);
	});

	it('never removes a locked chip', () => {
		const state = render(['beta'], ['alpha']);
		expect(chips()).toBe(2);
		key('Backspace');
		expect(state.value).toEqual([]);
		key('Backspace');
		expect(state.value).toEqual([]);
		expect(chips()).toBe(1);
	});
});

describe('ContextPicker untitled items', () => {
	it('shows an untitled item by its slug, as a chip and as an option', () => {
		render(['mango'], [], [item('mango', ''), item('alpha', 'Alpha')]);
		const chip = document.querySelector('[data-chip="mango"]')?.cloneNode(true) as HTMLElement | undefined;
		chip?.querySelector('button.action')?.remove();
		expect(chip?.textContent?.trim()).toBe('mango');
		input().dispatchEvent(new FocusEvent('focus'));
		flushSync();
		const row = document.querySelector('[data-option="mango"]');
		expect(row?.querySelector('.title')?.textContent).toBe('mango');
		expect(row?.querySelector('.slug')).toBeNull();
		expect(document.querySelector('[data-option="alpha"] .slug')?.textContent).toBe('alpha');
	});
});

describe('ContextPicker kind badge', () => {
	const open = () => {
		input().dispatchEvent(new FocusEvent('focus'));
		flushSync();
	};
	const badges = () =>
		[...document.querySelectorAll('[role="option"] [data-kind]')].map((b) => b.getAttribute('data-kind'));

	it('hides the kind when every item is the same kind', () => {
		render();
		open();
		expect(document.querySelectorAll('[role="option"]').length).toBe(3);
		expect(badges()).toEqual([]);
	});

	it('shows the kind on every row when memories and prompts mix', () => {
		render([], [], [item('alpha', 'Alpha'), item('review', 'Review', 'prompt')]);
		open();
		expect(badges().sort()).toEqual(['memory', 'prompt']);
	});

	it('keeps the badges while a filter narrows a mixed list to one kind', () => {
		render([], [], [item('alpha', 'Alpha'), item('review', 'Review', 'prompt')]);
		open();
		input().value = 'review';
		input().dispatchEvent(new Event('input', { bubbles: true }));
		flushSync();
		expect(badges()).toEqual(['prompt']);
	});
});

describe('ContextPicker empty list', () => {
	const typeQuery = (q: string) => {
		input().value = q;
		input().dispatchEvent(new Event('input', { bubbles: true }));
		flushSync();
	};

	it('opens no listbox when nothing exists and the filter is empty', () => {
		render([], [], []);
		input().dispatchEvent(new FocusEvent('focus'));
		flushSync();
		expect(document.body.textContent).not.toContain('No match.');
	});

	it('says No match. when a filter matches nothing', () => {
		render();
		input().dispatchEvent(new FocusEvent('focus'));
		typeQuery('zzz');
		expect(document.body.textContent).toContain('No match.');
	});
});
