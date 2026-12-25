// @vitest-environment happy-dom
import { mount, unmount } from 'svelte';
import { afterEach, describe, expect, it } from 'vitest';
import TargetPills from './TargetPills.svelte';
import { emptyMatch } from './context.logic';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const whenPills = () =>
	[...document.querySelectorAll<HTMLElement>('[data-pill="when"]')].map((p) => ({
		text: p.textContent,
		title: p.title
	}));

describe('TargetPills', () => {
	it('abbreviates a path pill and keeps the full path in its title', () => {
		comp = mount(TargetPills, {
			target: document.body,
			props: {
				match: {
					...emptyMatch(),
					paths: ['/Users/dorsk/Documents/Dev/Base/project'],
					adapters: ['codex']
				},
				isGroup: () => false,
				name: (id: string) => id,
				labelName: (id: string) => id
			}
		});
		expect(whenPills()).toEqual([
			{ text: '~/D/D/B/project', title: 'Only when: /Users/dorsk/Documents/Dev/Base/project' },
			{ text: 'codex', title: 'Only when: codex' }
		]);
	});
});
