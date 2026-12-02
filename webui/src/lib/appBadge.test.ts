import { describe, expect, it, vi } from 'vitest';
import { setAppBadge } from './appBadge';

const badgeNav = () => ({
	setAppBadge: vi.fn(() => Promise.resolve()),
	clearAppBadge: vi.fn(() => Promise.resolve())
});

describe('setAppBadge', () => {
	it('sets the count on the app icon', () => {
		const nav = badgeNav();
		setAppBadge(3, nav);
		expect(nav.setAppBadge).toHaveBeenCalledWith(3);
		expect(nav.clearAppBadge).not.toHaveBeenCalled();
	});

	it('clears the badge at zero', () => {
		const nav = badgeNav();
		setAppBadge(0, nav);
		expect(nav.clearAppBadge).toHaveBeenCalledOnce();
		expect(nav.setAppBadge).not.toHaveBeenCalled();
	});

	it('does nothing where the Badging API is missing', () => {
		expect(() => setAppBadge(2, {})).not.toThrow();
		expect(() => setAppBadge(2, undefined)).not.toThrow();
	});

	it('swallows a rejected badge update', async () => {
		const nav = { setAppBadge: vi.fn(() => Promise.reject(new Error('denied'))), clearAppBadge: vi.fn() };
		expect(() => setAppBadge(1, nav)).not.toThrow();
		await Promise.resolve();
	});
});
