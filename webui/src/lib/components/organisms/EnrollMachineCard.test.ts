// @vitest-environment happy-dom
import { flushSync, mount, tick, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const q = vi.hoisted(() => ({ mintKey: vi.fn(), scopes: ['read', 'spawn', 'dispatch', 'enroll'] }));
vi.mock('#lib/features.svelte.ts', () => ({ hasFeature: () => true }));
vi.mock('#lib/queries/index.ts', () => ({
	useMe: () => ({ data: { user_id: 'u-me', scopes: q.scopes } }),
	useVersion: () => ({ data: { version: '1.2.3', repo_url: 'https://github.com/DorskFR/cctui' } }),
	useUserActions: () => ({ mintKey: q.mintKey })
}));

import EnrollMachineCard from './EnrollMachineCard.svelte';

let comp: ReturnType<typeof mount> | null = null;
const show = () => {
	comp = mount(EnrollMachineCard, { target: document.body });
	flushSync();
};
const box = () => document.body.querySelector('[data-journey="enroll-cmd"]')!;
const button = () => box().querySelector('button')!;

beforeEach(() => {
	q.mintKey.mockReset().mockResolvedValue({ key: 'cctui_u_fresh' });
	q.scopes = ['read', 'spawn', 'dispatch', 'enroll'];
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

describe('EnrollMachineCard', () => {
	it('mints nothing until asked, then a token for a quarter of an hour', async () => {
		show();
		expect(q.mintKey).not.toHaveBeenCalled();
		expect(box().textContent).toContain('/releases/download/v1.2.3/install.sh');
		expect(box().querySelector('.truncate')).toBeNull();

		const before = Date.now();
		button().click();
		await vi.waitFor(() => expect(box().textContent).toContain('--token cctui_u_fresh'));
		const [uid, , scopes, expires] = q.mintKey.mock.calls[0];
		expect(uid).toBe('u-me');
		expect(scopes).toEqual(['read', 'spawn', 'dispatch', 'enroll']);
		const minutes = ((expires as Date).getTime() - before) / 60_000;
		expect(minutes).toBeGreaterThanOrEqual(15);
		expect(minutes).toBeLessThan(16);
		expect(button().textContent).toContain('Copy');
	});

	it('offers a new token once the one shown has ended', async () => {
		vi.useFakeTimers();
		show();
		button().click();
		await vi.advanceTimersByTimeAsync(0);
		flushSync();
		expect(box().textContent).toContain('cctui_u_fresh');
		await vi.advanceTimersByTimeAsync(15 * 60_000);
		flushSync();
		expect(box().textContent).not.toContain('cctui_u_fresh');
		expect(button().textContent).toContain('Create token');
		vi.useRealTimers();
	});

	it('cannot enroll without the permission, and says so', async () => {
		q.scopes = ['read', 'spawn'];
		show();
		await tick();
		expect(button().disabled).toBe(true);
		expect(document.body.textContent).toContain('enroll permission');
	});
});
