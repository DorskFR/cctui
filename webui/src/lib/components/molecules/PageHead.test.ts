// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from 'vitest';
import { createRawSnippet, flushSync, mount, unmount } from 'svelte';
import PageHead from './PageHead.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const action = createRawSnippet(() => ({ render: () => '<button data-action>New</button>' }));

function render(props: { title: string; info?: string; children?: typeof action }) {
	comp = mount(PageHead, { target: document.body, props });
	flushSync();
	return document.querySelector('[data-pagehead]') as HTMLElement;
}

describe('PageHead', () => {
	it('renders the title as the page h1 and nothing else without info or actions', () => {
		const head = render({ title: 'Webhooks' });
		const h1 = head.querySelector('h1');
		expect(h1?.textContent?.trim()).toBe('Webhooks');
		expect(head.querySelector('[data-pagehead-info]')).toBeNull();
		expect(head.textContent?.trim()).toBe('Webhooks');
	});

	it('keeps explanatory copy out of the visible header, behind a focusable info trigger', () => {
		const info = 'Signed URLs other services call.';
		const head = render({ title: 'Webhooks', info });
		const trigger = head.querySelector<HTMLElement>('[data-pagehead-info]');
		expect(trigger).not.toBeNull();
		expect(trigger?.getAttribute('tabindex')).toBe('0');
		expect(trigger?.getAttribute('aria-label')).toBeTruthy();
		expect(head.querySelector('h1')?.textContent).not.toContain(info);
		const tip = head.querySelector<HTMLElement>('[role="tooltip"]');
		expect(tip?.textContent?.trim()).toBe(info);
		expect(tip?.hasAttribute('popover')).toBe(true);
		expect(trigger?.getAttribute('aria-describedby')).toBe(tip?.id);
	});

	it('puts the actions in the same row as the title', () => {
		const head = render({ title: 'Schedules', children: action });
		expect(head.querySelector('[data-action]')?.parentElement).toBe(head);
		expect(document.querySelectorAll('h1')).toHaveLength(1);
	});
});
