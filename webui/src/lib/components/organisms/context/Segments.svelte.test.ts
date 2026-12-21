// @vitest-environment happy-dom
import { mount, unmount } from 'svelte';
import { afterEach, describe, expect, it } from 'vitest';
import Segments from './Segments.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const options = [
	{ value: 'list', label: 'List' },
	{ value: 'matrix', label: 'Matrix' }
];

function group(props: { accent?: boolean } = {}) {
	comp = mount(Segments, { target: document.body, props: { options, value: 'list', label: 'View', ...props } });
	return document.querySelector('[role="radiogroup"]') as HTMLElement;
}

describe('Segments', () => {
	it('keeps the default look without the accent prop', () => {
		const g = group();
		expect(g.classList.contains('accent')).toBe(false);
		expect(g.querySelector('[aria-checked="true"]')?.textContent?.trim()).toBe('List');
	});

	it('adds the accent fill only when asked', () => {
		const g = group({ accent: true });
		expect(g.classList.contains('accent')).toBe(true);
	});
});
