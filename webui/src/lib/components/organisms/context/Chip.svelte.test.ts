// @vitest-environment happy-dom
import { mount, unmount } from 'svelte';
import { afterEach, describe, expect, it } from 'vitest';
import Chip from './Chip.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

function render(pressed: boolean) {
	const clicks: string[] = [];
	comp = mount(Chip, {
		target: document.body,
		props: { id: 'box-a', label: 'box-a', pressed, onclick: () => clicks.push('box-a') }
	});
	return { clicks, button: document.querySelector('[data-chip="box-a"]') as HTMLButtonElement };
}

describe('Chip', () => {
	it('marks an unpressed chip with aria-pressed=false and no check', () => {
		const { button } = render(false);
		expect(button.getAttribute('aria-pressed')).toBe('false');
		expect(button.querySelector('svg')).toBeNull();
		expect(button.textContent?.trim()).toBe('box-a');
	});

	it('marks a pressed chip with aria-pressed=true and a check icon', () => {
		const { button } = render(true);
		expect(button.getAttribute('aria-pressed')).toBe('true');
		expect(button.querySelector('svg')).not.toBeNull();
	});

	it('calls onclick when clicked', () => {
		const { clicks, button } = render(false);
		button.click();
		expect(clicks).toEqual(['box-a']);
	});
});
