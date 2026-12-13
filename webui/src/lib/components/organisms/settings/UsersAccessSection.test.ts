// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/components/organisms/access/AccessPanel.svelte', async () => ({
	default: (await import('./panel.stub.svelte')).default
}));
vi.mock('#lib/components/organisms/DispatchersPanel.svelte', async () => ({
	default: (await import('./panel.stub.svelte')).default
}));
vi.mock('./SessionVisibilityGroup.svelte', async () => ({
	default: (await import('./panel.stub.svelte')).default
}));

import { m } from '#lib/paraglide/messages.js';
import UsersAccessSection from './UsersAccessSection.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	history.replaceState(null, '', '/');
});

function render(hash = '') {
	history.replaceState(null, '', `/settings/instance${hash}`);
	comp = mount(UsersAccessSection, { target: document.body, props: { isAdmin: true, active: true } });
	flushSync();
}

const sheet = () => document.querySelector('dialog [data-editor-sheet]');

describe('UsersAccessSection', () => {
	it('shows users and dispatchers as summary rows, the panels out of sight', () => {
		render();
		const rows = [...document.querySelectorAll<HTMLElement>('[data-journey="page"]')];
		expect(rows.map((r) => r.dataset.journeyKey)).toEqual(['users', 'dispatchers']);
		expect(rows[0]?.textContent).toContain(m.settings_nav_users());
		expect(document.querySelectorAll('[data-editor-stash] [data-panel-stub]')).toHaveLength(2);
		expect(sheet()).toBeNull();
	});

	it('opens the dispatchers sheet for a #instance-dispatchers link', () => {
		render('#instance-dispatchers');
		expect(sheet()?.querySelector('#instance-dispatchers')).not.toBeNull();
	});

	it('leaves the dispatchers title to the sheet header, not the panel too', () => {
		render('#instance-dispatchers');
		const panel = sheet()?.querySelector<HTMLElement>('#instance-dispatchers [data-panel-stub]');
		expect(panel?.dataset.heading).toBe('false');
	});

	it('opens the users sheet for a #instance-users-list link', () => {
		render('#instance-users-list');
		expect(sheet()?.querySelector('#instance-users-list')).not.toBeNull();
	});
});
