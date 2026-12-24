// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mount, unmount } from 'svelte';
import type { SessionContextResponse } from '@bindings/SessionContextResponse';

const received = vi.hoisted(() => ({ data: undefined as SessionContextResponse | undefined }));
vi.mock('#lib/queries/index.ts', () => ({
	useSessionContext: () => ({ data: received.data, isError: false }),
	useContextItems: () => ({ data: [] }),
	useAttachContext: () => vi.fn(),
	newerVersion: () => null
}));

import SessionContextChip from './SessionContextChip.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const entry = (id: string, kind: string, title: string, source: string) => ({
	id,
	kind,
	name: title.toLowerCase(),
	title,
	version: 1,
	source
}) as SessionContextResponse['rules'][number];

describe('SessionContextChip', () => {
	it('chip_counts_all_machines_entries', () => {
		received.data = {
			rules: [
				entry('r1', 'rule', 'Everywhere', 'all_machines'),
				entry('r2', 'rule', 'Pinned', 'this_machine')
			],
			memories: [entry('m1', 'memory', 'Notes', 'attached')],
			dropped: []
		};
		comp = mount(SessionContextChip, {
			target: document.body,
			props: { sessionId: 's1', canAttach: false }
		});
		const chip = document.querySelector('[data-journey="session-context"]') as HTMLElement;
		expect(chip.querySelector('.narrow')?.textContent?.trim()).toBe('3');
		expect(chip.querySelector('.wide')?.textContent).toBe('2 rules · 1 memories');
	});
});
