// @vitest-environment happy-dom
import { afterEach, expect, it } from 'vitest';
import { mount, unmount } from 'svelte';
import LineDelivery from './LineDelivery.svelte';
import type { Line } from './types';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

it.each([
	[undefined, 'sending…'],
	[1, 'sending…'],
	[2, 'retrying… (2/5)'],
	[5, 'retrying… (5/5)']
])('after %s silent attempts a message says %s', (attempt, text) => {
	const ln = { ts: 1, text: 'hi', pending: true, retrying: attempt && { attempt, max: 5 } } as unknown as Line;
	comp = mount(LineDelivery, {
		target: document.body,
		props: { ln, archived: false, queueWaiting: false, onretry: () => {}, onedit: () => {} }
	});
	expect(document.querySelector('.meta-end')?.textContent?.trim()).toBe(text);
});
