// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import SendButton from './SendButton.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

function render(over: Record<string, unknown> = {}) {
	const onclick = vi.fn();
	comp = mount(SendButton, {
		target: document.body,
		props: {
			items: [],
			disabled: false,
			uploading: false,
			cacheCold: true,
			coldImminent: false,
			coldCountdownSecs: null,
			burstTokens: 93_000,
			onclick,
			...over
		}
	});
	flushSync();
	const split = document.querySelector<HTMLElement>('[data-tsu="SplitButton"]')!;
	const main = split.querySelector<HTMLButtonElement>('.split-main button')!;
	return { main, title: split.title, onclick };
}

describe('SendButton', () => {
	it('labels a cold Send that launches the follow-up, with a tooltip saying so', () => {
		const { main, title } = render({ route: 'launch' });
		expect(main.textContent).toMatch(/^\s*Follow-up ❄️ ~93/);
		expect(title).toMatch(/new session/i);
		expect(title).toMatch(/archive/i);
	});

	it('labels the follow-up under the modal route too', () => {
		const { main } = render({ route: 'followup' });
		expect(main.textContent).toMatch(/^\s*Follow-up ❄️/);
	});

	it('keeps Send while cold when Send sends in place', () => {
		const { main, title } = render({ route: 'send' });
		expect(main.textContent).toMatch(/^\s*Send ❄️ ~93/);
		expect(title).toMatch(/idle for a while/);
	});

	it('keeps a warm Send unchanged whatever the route', () => {
		const { main } = render({ cacheCold: false, route: 'launch' });
		expect(main.textContent?.trim()).toBe('Send');
	});

	it('shows progress and disables itself while the follow-up launches', () => {
		const { main } = render({ route: 'launch', launching: true });
		expect(main.textContent).not.toContain('❄️');
		expect(main.textContent).toMatch(/follow-up/i);
		expect(main.disabled).toBe(true);
	});
});

describe('SendButton without a menu', () => {
	it('is a plain button with no caret, still sending on click', () => {
		const onclick = vi.fn();
		comp = mount(SendButton, {
			target: document.body,
			props: {
				items: [],
				menu: false,
				disabled: false,
				uploading: false,
				cacheCold: false,
				coldImminent: false,
				coldCountdownSecs: null,
				burstTokens: null,
				onclick
			}
		});
		flushSync();
		expect(document.querySelector('[data-tsu="SplitButton"]')).toBeNull();
		const button = document.querySelector<HTMLButtonElement>('button')!;
		expect(button.textContent?.trim()).toBe('Send');
		expect(document.querySelectorAll('button')).toHaveLength(1);
		button.click();
		expect(onclick).toHaveBeenCalledTimes(1);
	});
});

describe('SendButton emphasis', () => {
	it('stays quiet until the composer is armed', () => {
		const { main } = render({ cacheCold: false, armed: false });
		expect(main.className).not.toContain('btn-primary');
		expect(main.className).toContain('btn-ghost');
	});

	it('fills as the primary once armed', () => {
		const { main } = render({ cacheCold: false, armed: true });
		expect(main.className).toContain('btn-primary');
	});
});

describe('SendButton without a menu', () => {
	it('is a ghost button until armed', () => {
		comp = mount(SendButton, {
			target: document.body,
			props: {
				items: [],
				disabled: false,
				uploading: false,
				cacheCold: false,
				coldImminent: false,
				coldCountdownSecs: null,
				burstTokens: null,
				menu: false,
				armed: false,
				onclick: vi.fn()
			}
		});
		flushSync();
		expect(document.querySelector('[data-tsu="SplitButton"]')).toBeNull();
		expect(document.querySelector('button')?.className).toContain('btn-ghost');
	});
});
