// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { state } from './shell.fixture.svelte.ts';

vi.mock('$app/state', () => ({ updated: state }));
vi.mock('$app/env', () => ({ browser: true, version: 'v1' }));

const { GIVE_UP_MS, shell } = await import('./shell.svelte.ts');
const { default: Watch } = await import('./shell.fixture.svelte');

const worker = Object.assign(new EventTarget(), { controller: { postMessage: vi.fn() } });
const says = (version: string) =>
	worker.dispatchEvent(new MessageEvent('message', { data: { type: 'shell-ready', version } }));

let comp: ReturnType<typeof mount>;
beforeEach(() => {
	vi.useFakeTimers();
	vi.stubGlobal('navigator', { serviceWorker: worker });
	comp = mount(Watch, { target: document.body });
	flushSync();
});
afterEach(() => {
	unmount(comp);
	vi.useRealTimers();
	vi.unstubAllGlobals();
});

describe('a new version', () => {
	it('is offered once its files are on the device', () => {
		expect(worker.controller.postMessage).toHaveBeenCalledWith({ type: 'shell-hello', version: 'v1' });
		says('v1');
		state.current = true;
		flushSync();
		expect(worker.controller.postMessage).toHaveBeenLastCalledWith({ type: 'shell-sync' });
		expect(shell.fresh, 'the files are still coming').toBe(false);
		says('v2');
		flushSync();
		expect(shell.fresh).toBe(true);
	});

	it('is offered anyway when the download never ends', () => {
		says('v1');
		flushSync();
		expect(shell.fresh).toBe(false);
		vi.advanceTimersByTime(GIVE_UP_MS);
		flushSync();
		expect(shell.fresh).toBe(true);
	});
});
