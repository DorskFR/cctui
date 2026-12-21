// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import Host from './MessageBubble.host.test.svelte';
import { ScrollController } from './scroll.svelte';

const flush = () => new Promise((r) => setTimeout(r, 0));

// happy-dom lays nothing out; a long reply is one taller than its clamp.
let restore: (() => void)[] = [];
beforeEach(() => {
	for (const [prop, value] of [
		['scrollHeight', 2000],
		['clientHeight', 500]
	] as const) {
		const prev = Object.getOwnPropertyDescriptor(HTMLElement.prototype, prop);
		Object.defineProperty(HTMLElement.prototype, prop, { configurable: true, get: () => value });
		restore.push(() => {
			if (prev) Object.defineProperty(HTMLElement.prototype, prop, prev);
		});
	}
});

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	for (const r of restore) r();
	restore = [];
	document.body.innerHTML = '';
});

const bubble = () => document.querySelector('.bubble') as HTMLElement;
const toggle = () => document.querySelector('[data-bubble-toggle]') as HTMLButtonElement | null;

describe('MessageBubble expanded state', () => {
	it('survives a remount of the bubble', async () => {
		const scroll = new ScrollController();
		const props = { expansions: scroll.expansions, seq: 42, html: '<p>long</p>' };
		comp = mount(Host, { target: document.body, props });
		await flush();
		expect(bubble().classList.contains('clamped')).toBe(true);
		toggle()?.click();
		flushSync();
		expect(bubble().classList.contains('clamped')).toBe(false);

		unmount(comp);
		comp = mount(Host, { target: document.body, props });
		await flush();
		expect(bubble().classList.contains('clamped')).toBe(false);
		expect(toggle()?.getAttribute('aria-expanded')).toBe('true');
	});

	it('opens the newest reply when the next one arrives under a reader scrolled up', async () => {
		const scroll = new ScrollController();
		scroll.unstick();
		const props = $state({ expansions: scroll.expansions, seq: 9, html: '<p>long</p>', unclamped: true });
		comp = mount(Host, { target: document.body, props });
		await flush();
		props.unclamped = false;
		flushSync();
		await flush();
		expect(bubble().classList.contains('clamped')).toBe(false);
		expect(scroll.expansions.isOpen(9)).toBe(true);
	});

	it('lets the previous reply clamp when the reader follows the bottom', async () => {
		const scroll = new ScrollController();
		const props = $state({ expansions: scroll.expansions, seq: 9, html: '<p>long</p>', unclamped: true });
		comp = mount(Host, { target: document.body, props });
		await flush();
		props.unclamped = false;
		flushSync();
		await flush();
		expect(bubble().classList.contains('clamped')).toBe(true);
	});
});
