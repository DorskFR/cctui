// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ContextItem } from '@bindings/ContextItem';
import type { ContextRevision } from '@bindings/ContextRevision';
import RevisionsTab from './RevisionsTab.svelte';
import { emptyMatch, toSpec } from './context.logic';

const item = (over: Partial<ContextItem> = {}): ContextItem => ({
	id: 'i-1',
	user_id: 'alice',
	kind: 'rule',
	name: 'cli-tools',
	title: 'CLI tools',
	body: 'use gh\nuse yt',
	scope: 'user',
	scope_ref: null,
	match: emptyMatch(),
	tags: [],
	enabled: true,
	must_deliver: false,
	version: 3,
	pending: null,
	created_by_session: null,
	updated_by_session: null,
	created_at: '2026-11-01T00:00:00Z',
	updated_at: '2026-11-03T00:00:00Z',
	...over
});
const rev = (version: number, body: string, by: string | null = null, user?: string): ContextRevision => ({
	version,
	spec: { ...toSpec(item()), body },
	by_session: by,
	...(user ? { by_user: `u-${user}`, by_user_name: user } : {}),
	created_at: `2026-11-0${version}T00:00:00Z`
});
const revisions = [rev(3, 'use gh\nuse yt', null, 'bob'), rev(2, 'use gh', 'aaaabbbb-cccc'), rev(1, 'use git')];

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

function render(over: Record<string, unknown> = {}) {
	const props = {
		item: item(),
		revisions,
		loading: false,
		busy: false,
		dirty: false,
		summary: () => 'my machines',
		onrestore: vi.fn(),
		onsettle: vi.fn(),
		...over
	};
	comp = mount(RevisionsTab, { target: document.body, props });
	flushSync();
	return props;
}
const pick = (v: string) => {
	(document.querySelector(`[data-rev="${v}"]`) as HTMLElement).click();
	flushSync();
};
const button = (text: string) =>
	[...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === text) as HTMLButtonElement | undefined;

describe('RevisionsTab', () => {
	it('lists versions newest first, the current one marked, authors named', () => {
		render();
		const rows = [...document.querySelectorAll('[data-rev]')].map((r) => r.getAttribute('data-rev'));
		expect(rows).toEqual(['3', '2', '1']);
		expect(document.querySelector('[data-rev="3"]')?.textContent).toContain('current');
		expect(document.querySelector('[data-rev="1"]')?.textContent).toContain('you');
		expect(document.querySelector('[data-rev="2"] a')?.getAttribute('href')).toBe('/sessions/aaaabbbb-cccc');
	});

	it('names the user who made a human revision', () => {
		render();
		const v3 = document.querySelector('[data-rev="3"] small')?.textContent ?? '';
		expect(v3).toContain('bob');
		expect(v3).not.toContain('you');
	});

	it('diffs the selected version against the one before and restores it', () => {
		const props = render();
		expect(button('Restore v3')).toBeUndefined();
		pick('2');
		expect(document.body.textContent).toContain('v2 against v1');
		const diff = document.querySelector('[data-diff]')!;
		expect(diff.querySelector('.d-del')?.textContent).toBe('- use git');
		expect(diff.querySelector('.d-add')?.textContent).toBe('+ use gh');
		button('Restore v2')!.click();
		expect(props.onrestore).toHaveBeenCalledWith(revisions[1]);
	});

	it('will not restore over unsaved edits', () => {
		render({ dirty: true });
		pick('1');
		expect(button('Restore v1')?.disabled).toBe(true);
	});

	it('puts a pending proposal first, against the live version, with Approve and Reject', () => {
		const pending = { ...toSpec(item()), body: 'use gh\nuse yt\nuse shop', title: 'CLI tools, all of them' };
		const props = render({ item: item({ pending, updated_by_session: 'ddddeeee-ffff' }) });
		expect(document.querySelector('[data-rev]')?.getAttribute('data-rev')).toBe('pending');
		expect(document.body.textContent).toContain('awaiting approval');
		expect(document.body.textContent).toContain('Proposed change against v3');
		expect(document.querySelector('.change')?.textContent).toContain('title');
		expect(document.querySelector('[data-diff] .d-add')?.textContent).toBe('+ use shop');
		button('Approve')!.click();
		button('Reject')!.click();
		expect(props.onsettle.mock.calls).toEqual([[true], [false]]);
	});

	it('shows the live version when the server keeps no history yet', () => {
		render({ revisions: [] });
		expect([...document.querySelectorAll('[data-rev]')].map((r) => r.getAttribute('data-rev'))).toEqual(['3']);
		expect(document.body.textContent).toContain('v3, first version');
	});
});
