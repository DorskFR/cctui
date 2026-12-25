// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, tick, unmount } from 'svelte';

const calls = vi.hoisted(() => ({
	log: [] as string[],
	arm: vi.fn(),
	toastError: vi.fn()
}));
vi.mock('./archiveWhenDone', () => ({ setArchiveWhenDone: calls.arm }));
vi.mock('#lib/toast.svelte.ts', () => ({ toasts: { error: calls.toastError, info: vi.fn(), ok: vi.fn() } }));

import SendButton from './SendButton.svelte';

let comp: ReturnType<typeof mount> | null = null;
beforeEach(() => {
	calls.log.length = 0;
	calls.arm.mockReset().mockImplementation(async () => {
		calls.log.push('arm');
	});
	calls.toastError.mockReset();
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

function render(over: Record<string, unknown> = {}) {
	const onclick = vi.fn(() => calls.log.push('send'));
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
			onclick,
			...over
		}
	});
	flushSync();
	return { onclick };
}

// happy-dom has no Popover API: open the caret's panel by its toggle event.
async function openMenu() {
	const panel = document.querySelector<HTMLElement>('[data-tsu="SplitButton"] [popover]');
	if (!panel) throw new Error('caret menu did not render');
	(panel as HTMLElement & { hidePopover?: () => void }).hidePopover = () => {};
	panel.dispatchEvent(Object.assign(new Event('toggle'), { newState: 'open' }));
	await tick();
	flushSync();
}

const entry = () =>
	[...document.querySelectorAll<HTMLElement>('[role="menu"] [role="menuitem"]')].find((b) =>
		(b.textContent ?? '').includes('Send and archive when done')
	);

const settle = async () => {
	for (let i = 0; i < 4; i++) await Promise.resolve();
	flushSync();
};

describe('SendButton: Send and archive when done', () => {
	it('offers the entry, even with no other menu, when a session can be armed', async () => {
		render({ archiveWhenDone: 's-1' });
		expect(document.querySelector('[data-tsu="SplitButton"]')).not.toBeNull();
		await openMenu();
		expect(entry()).toBeDefined();
	});

	it('arms the session first, then sends the message', async () => {
		const { onclick } = render({ archiveWhenDone: 's-1' });
		await openMenu();
		expect(entry()).toBeDefined();
		entry()?.click();
		await settle();
		expect(calls.arm).toHaveBeenCalledWith('s-1', true);
		expect(onclick).toHaveBeenCalledTimes(1);
		expect(calls.log).toEqual(['arm', 'send']);
	});

	it('does not send when the arm is refused', async () => {
		calls.arm.mockImplementation(async () => {
			throw new Error('no such session, or it is archived');
		});
		const { onclick } = render({ archiveWhenDone: 's-1' });
		await openMenu();
		expect(entry()).toBeDefined();
		entry()?.click();
		await settle();
		expect(onclick).not.toHaveBeenCalled();
		expect(calls.toastError).toHaveBeenCalledTimes(1);
	});

	it('leaves the entry out without a session to arm', () => {
		render({ archiveWhenDone: null });
		expect(document.querySelector('[data-tsu="SplitButton"]')).toBeNull();
	});
});
