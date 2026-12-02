// @vitest-environment happy-dom
import { describe, expect, it, vi } from 'vitest';

vi.mock('$app/environment', () => ({ browser: true }));
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

const setAppBadge = vi.fn(() => Promise.resolve());
const clearAppBadge = vi.fn(() => Promise.resolve());
Object.defineProperty(navigator, 'setAppBadge', { value: setAppBadge, configurable: true });
Object.defineProperty(navigator, 'clearAppBadge', { value: clearAppBadge, configurable: true });

const { notify } = await import('./notify.svelte');

describe('app icon badge', () => {
	it('mirrors the Needs-you count and only updates on change', () => {
		notify.setUnread(0);
		expect(clearAppBadge).toHaveBeenCalledOnce();

		notify.setUnread(2);
		notify.setUnread(2);
		expect(setAppBadge).toHaveBeenCalledOnce();
		expect(setAppBadge).toHaveBeenLastCalledWith(2);

		notify.setInstanceName('home');
		expect(setAppBadge).toHaveBeenCalledOnce();

		notify.setUnread(0);
		expect(clearAppBadge).toHaveBeenCalledTimes(2);
		expect(document.title).toBe('cctui (home)');
	});
});
