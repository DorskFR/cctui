// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { m } from '#lib/paraglide/messages.js';
import { reactiveProps } from './listBoundary.props.svelte.ts';
import Host from './listBoundary.host.test.svelte';

let comp: ReturnType<typeof mount> | null = null;
const text = () => document.body.textContent?.replace(/\s+/g, ' ').trim() ?? '';

beforeEach(() => {
	vi.useFakeTimers();
	vi.spyOn(console, 'error').mockImplementation(() => {});
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	vi.useRealTimers();
	vi.restoreAllMocks();
});

function render(ids: string[]) {
	const props = reactiveProps({ ids });
	comp = mount(Host, { target: document.body, props });
	flushSync();
	return props;
}

it('holds a broken list in its own place and recovers once the list is right again', () => {
	const props = render(['a', 'b']);
	props.ids = ['a', 'a'];
	flushSync();
	expect(text()).toContain('beside');
	expect(text()).toContain(m.common_error());
	props.ids = ['a', 'c'];
	flushSync();
	vi.advanceTimersByTime(100);
	flushSync();
	expect(text()).toContain('ac');
	expect(text()).not.toContain(m.common_error());
});

it('stops retrying by itself, and the button tries again', () => {
	const props = render(['a', 'b']);
	props.ids = ['a', 'a'];
	flushSync();
	for (let n = 0; n < 6; n++) {
		vi.advanceTimersByTime(100);
		flushSync();
	}
	expect(vi.mocked(console.error)).toHaveBeenCalledTimes(3);
	props.ids = ['a'];
	flushSync();
	document.querySelector('button')?.click();
	flushSync();
	expect(document.querySelector('i')?.textContent).toBe('a');
});
