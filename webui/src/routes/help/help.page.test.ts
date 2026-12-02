// @vitest-environment happy-dom
import { flushSync, mount, tick, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/journey.ts', () => ({
	DONE_PROBES: {},
	GUIDES_ROUTE: '/help',
	READINESS: {},
	offeredJourneys: () => [],
	startGuide: vi.fn(),
	translate: (t: unknown) => t,
	guideReady: async () => true,
	guidesDone: async () => ({}),
	readinessHint: () => undefined,
	startFailureMessage: () => undefined
}));

const replayGuide = vi.hoisted(() => vi.fn(async () => ({ ok: true })));
vi.mock('#lib/guides.ts', async (importOriginal) => ({
	...(await importOriginal<typeof import('#lib/guides.ts')>()),
	guideEntries: () => [
		{ id: 'welcome', version: 1, title: 'Welcome tour', description: 'Every screen, once.' },
		{ id: 'sessions-list', version: 1, title: 'The sessions list', description: 'Read the list.' }
	],
	replayGuide
}));

import { m } from '#lib/paraglide/messages.js';
import HelpPage from './+page.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	replayGuide.mockClear();
});

async function render() {
	comp = mount(HelpPage, { target: document.body });
	flushSync();
	await tick();
	flushSync();
}

const guideRow = (id: string) =>
	document.querySelector<HTMLElement>(`[data-journey="guide"][data-journey-key="${id}"]`);

describe('Help page', () => {
	it('carries the guides curriculum under its own title', async () => {
		await render();
		expect(document.querySelector('h1')?.textContent).toContain(m.settings_help_title());
		expect(document.querySelector('[data-help-guides]')).not.toBeNull();
		expect(guideRow('welcome')?.textContent).toContain('Welcome tour');
		expect(guideRow('sessions-list')).not.toBeNull();
	});

	it('starts a guide from its row', async () => {
		await render();
		document.querySelector<HTMLButtonElement>('[data-journey="launch"][data-journey-key="welcome"]')?.click();
		await tick();
		expect(replayGuide).toHaveBeenCalledWith('welcome', expect.anything());
	});

	it('leaves resetting the guides to Settings', async () => {
		await render();
		const labels = [...document.querySelectorAll('button')].map((b) => b.textContent?.trim());
		expect(labels).not.toContain(m.settings_guides_reset());
	});
});
