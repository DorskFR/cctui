// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, expect, it } from 'vitest';
import PendingSpawnRows from './PendingSpawnRows.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(async () => {
	if (comp) await unmount(comp);
	comp = null;
	document.body.replaceChildren();
});

it('renders nothing without a pending spawn', () => {
	comp = mount(PendingSpawnRows, { target: document.body, props: { sp: { items: [] } } });
	flushSync();
	expect(document.querySelector('[data-journey-key="pending"]')).toBeNull();
});
