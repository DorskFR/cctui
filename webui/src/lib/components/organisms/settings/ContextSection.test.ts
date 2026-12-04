// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

const goto = vi.hoisted(() => vi.fn(async () => undefined));
vi.mock('$app/navigation', () => ({ goto }));
const items = vi.hoisted(() => ({
	data: [
		{ id: 'a', kind: 'rule', pending: null },
		{ id: 'b', kind: 'rule', pending: { body: 'x' } },
		{ id: 'c', kind: 'memory', pending: null },
		{ id: 'd', kind: 'prompt', pending: null }
	]
}));
vi.mock('#lib/queries/index.ts', () => ({ useContextItems: () => items }));

import ContextSection from './ContextSection.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	history.replaceState(null, '', '/');
	vi.clearAllMocks();
});

function render() {
	comp = mount(ContextSection, { target: document.body, props: {} });
	flushSync();
}

describe('Settings › Context', () => {
	it('is one summary row linking to the Context page', () => {
		render();
		expect(document.body.textContent).toContain('Rules: 2 · notes: 1 · templates: 1 · 1 to review');
		expect(document.querySelector('[data-context-open]')?.getAttribute('href')).toBe('/context');
		expect(document.querySelector('textarea, table')).toBeNull();
		expect(goto).not.toHaveBeenCalled();
	});

	it('forwards the old ?review deep link to the entry on the Context page', () => {
		history.replaceState(null, '', '/settings/privacy?review=item-9');
		render();
		expect(goto).toHaveBeenCalledWith('/context?review=item-9', { replaceState: true });
	});
});
