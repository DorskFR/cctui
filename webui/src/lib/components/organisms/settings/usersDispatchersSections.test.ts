// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/components/organisms/access/AccessPanel.svelte', async () => ({
	default: (await import('./panel.stub.svelte')).default
}));
vi.mock('#lib/components/organisms/DispatchersPanel.svelte', async () => ({
	default: (await import('./panel.stub.svelte')).default
}));

import { m } from '#lib/paraglide/messages.js';
import DispatchersSection from './DispatchersSection.svelte';
import { applySettingsFilter } from './settings.logic';
import UsersSection from './UsersSection.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

function render(section: typeof UsersSection, active: boolean) {
	comp = mount(section, { target: document.body, props: { active } });
	flushSync();
}
const panel = () => document.querySelector<HTMLElement>('[data-panel-stub]');

describe.each([
	['users', UsersSection, () => m.settings_nav_users()],
	['dispatchers', DispatchersSection, () => m.settings_nav_dispatchers()]
] as const)('the %s settings page', (id, section, label) => {
	it('shows its panel in the page, not in a dialog', () => {
		render(section, true);
		expect(panel()?.closest(`section#${id}`)).not.toBeNull();
		expect(document.querySelector('dialog')).toBeNull();
	});

	it('mounts no panel while another page is shown, and the search still finds it', () => {
		render(section, false);
		expect(panel()).toBeNull();
		expect(applySettingsFilter(document.body, label())).toBe(1);
	});
});

it('leaves the dispatchers title to the page, not the panel too', () => {
	render(DispatchersSection, true);
	expect(panel()?.dataset.heading).toBe('false');
});
