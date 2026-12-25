// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const api = vi.hoisted(() => ({ roomLimit: vi.fn(), setRoomLimit: vi.fn() }));
vi.mock('#lib/queries/index.ts', () => api);

import { m } from '#lib/paraglide/messages.js';
import RoomLimitGroup from './RoomLimitGroup.svelte';

const info = (n: number | null) => ({
	max_members: n ?? 32,
	default_max_members: 32,
	ceiling: 100,
	source: n === null ? 'default' : 'settings'
});

let comp: ReturnType<typeof mount> | null = null;
beforeEach(() => {
	vi.useFakeTimers();
	api.roomLimit.mockResolvedValue(info(40));
	api.setRoomLimit.mockImplementation(async (n: number | null) => info(n));
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	vi.useRealTimers();
	vi.clearAllMocks();
	document.body.innerHTML = '';
});

async function render() {
	comp = mount(RoomLimitGroup, { target: document.body });
	await vi.runAllTimersAsync();
	flushSync();
	const input = document.querySelector<HTMLInputElement>('[data-testid="room-limit"]');
	if (!input) throw new Error('no limit input');
	return input;
}
async function type(input: HTMLInputElement, v: string) {
	input.value = v;
	input.dispatchEvent(new Event('input', { bubbles: true }));
	flushSync();
	await vi.advanceTimersByTimeAsync(700);
}

describe('RoomLimitGroup', () => {
	it('saves a new limit on its own', async () => {
		await type(await render(), '64');
		expect(api.setRoomLimit).toHaveBeenCalledWith(64);
	});

	it.each(['1', '101', ''])('does not send %j, which the server refuses', async (v) => {
		await type(await render(), v);
		expect(api.setRoomLimit).not.toHaveBeenCalled();
	});

	it('goes back to the default', async () => {
		const input = await render();
		const reset = [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === m.settings_reset());
		reset?.click();
		await vi.runAllTimersAsync();
		flushSync();
		expect(api.setRoomLimit).toHaveBeenCalledWith(null);
		expect(input.value).toBe('32');
	});
});
