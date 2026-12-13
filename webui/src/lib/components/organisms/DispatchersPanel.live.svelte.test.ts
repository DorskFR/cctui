// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, tick, unmount } from 'svelte';
import type { UserDispatcher } from '#lib/queries/index.ts';
import { clockRunning } from '#lib/clock.svelte.ts';

const list = $state<{ isLoading: boolean; data: UserDispatcher[] }>({ isLoading: false, data: [] });
vi.mock('#lib/queries/index.ts', () => ({
	useUserDispatchers: () => list,
	useDispatcherActions: () => ({ enroll: vi.fn(), rename: vi.fn(), remove: vi.fn() }),
	useAccounts: () => ({ data: [] }),
	useAccountPools: () => ({ data: [] }),
	primaryProvider: () => null
}));
vi.mock('#lib/toast.svelte.ts', () => ({ toasts: { ok: vi.fn(), error: vi.fn() } }));

import DispatchersPanel from './DispatchersPanel.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	vi.useRealTimers();
	vi.unstubAllGlobals();
	list.data = [];
});

const row = (id: string, key_expires_at: string | null): UserDispatcher =>
	({
		id,
		name: `worker-${id}`,
		kind: 'docker',
		key_preview: 'abc…',
		key_expires_at,
		liveness: 'offline',
		connected: false,
		last_seen_at: new Date().toISOString(),
		default_account: null,
		default_pool: null
	}) as unknown as UserDispatcher;

describe('the Expires column clock', () => {
	it('turns a key that runs out while the panel is open into Expired, and stops ticking on unmount', async () => {
		vi.useFakeTimers({ now: Date.parse('2027-01-01T00:00:00Z') });
		list.data = [row('soon', '2027-01-01T00:00:20Z')];
		comp = mount(DispatchersPanel, { target: document.body });
		flushSync();
		const expires = () => document.querySelector('td[data-label="Expires"]');
		expect(expires()?.querySelector('.badge-warn')).not.toBeNull();

		vi.advanceTimersByTime(25_000);
		flushSync();
		const warn = expires()?.querySelector('.badge-warn');
		expect(warn?.textContent?.trim(), 'the badge text and the expiry flip share one clock').toBe('in 20s');

		vi.advanceTimersByTime(30_000);
		flushSync();
		expect(expires()?.querySelector('.badge-danger')?.textContent?.trim()).toBe('Expired');

		await unmount(comp);
		comp = null;
		await tick();
		expect(clockRunning()).toBe(false);
		expect(vi.getTimerCount()).toBe(0);
	});
});

describe('the stacked layout', () => {
	function measured(widthPx: number) {
		vi.stubGlobal(
			'ResizeObserver',
			class {
				constructor(private readonly cb: ResizeObserverCallback) {}
				observe() {
					this.cb([{ contentRect: { width: widthPx } } as ResizeObserverEntry], this as unknown as ResizeObserver);
				}
				unobserve() {}
				disconnect() {}
			}
		);
		list.data = [row('a', null)];
		comp = mount(DispatchersPanel, { target: document.body });
		flushSync();
		return document.querySelector('[data-tsu="DataTable"]') as HTMLElement;
	}

	it('stacks into cards in the 48–60rem band where the fixed columns leave the name no room', () => {
		expect(measured(55 * 16).hasAttribute('data-stacked')).toBe(true);
	});

	it('keeps Rename and Remove as direct buttons in the card title, with no one-item menu', () => {
		measured(24 * 16);
		const cell = document.querySelector('tbody td[data-role="title"]');
		const labels = [...(cell?.querySelectorAll('button') ?? [])].map((b) => b.textContent?.trim());
		expect(labels).toEqual(['Rename', 'Remove']);
		expect(cell?.querySelector('[aria-label^="More actions"]')).toBeNull();
	});

	it('keeps the table above 60rem', () => {
		expect(measured(64 * 16).hasAttribute('data-stacked')).toBe(false);
	});
});
