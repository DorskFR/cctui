// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ContextItem } from '@bindings/ContextItem';
import ContextTable from './ContextTable.svelte';
import { emptyMatch } from './context.logic';
import type { World } from './coverage.logic';

const world: World = {
	me: 'alice',
	machines: [
		{ id: 'box-a', owner: 'alice', name: 'box-a', online: true },
		{ id: 'worker-1', owner: 'alice', name: 'worker-1', online: true }
	],
	groups: [
		{ id: 'g-workers', user_id: 'alice', name: 'Workers', machine_ids: ['worker-1'], created_at: '', updated_at: '' }
	]
};

const item = (over: Partial<ContextItem>): ContextItem => ({
	id: 'i-1',
	user_id: 'alice',
	kind: 'memory',
	name: 'house-style',
	title: 'House style',
	body: 'be terse',
	scope: 'user',
	scope_ref: null,
	match: emptyMatch(),
	tags: [],
	enabled: true,
	must_deliver: false,
	version: 2,
	pending: null,
	created_by_session: null,
	updated_by_session: null,
	created_at: '2026-11-01T00:00:00Z',
	updated_at: '2026-11-01T00:00:00Z',
	...over
});

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

function render(rows: ContextItem[], over: Record<string, unknown> = {}) {
	const props = {
		rows,
		selected: null,
		checked: new Set<string>(),
		sort: 'enforced' as const,
		target: null,
		world,
		compact: false,
		isGroup: (id: string) => id === 'g-workers' || id.startsWith('@'),
		name: (id: string) => ({ '@mine': 'My machines', 'g-workers': 'Workers' })[id] ?? id,
		labelName: (id: string) => id,
		onopen: vi.fn(),
		oncheck: vi.fn(),
		onenforce: vi.fn(),
		...over
	};
	comp = mount(ContextTable, { target: document.body, props });
	flushSync();
	return props;
}

describe('ContextTable', () => {
	it('labels each row by slug first, with the title after it', () => {
		render([item({ name: 'cli-tools', title: 'CLI tools' })]);
		const entry = document.querySelector('[data-row="cli-tools"] .c-entry')!;
		const slug = entry.querySelector('[data-slug]')!;
		const title = entry.querySelector('[data-title]')!;
		expect(slug.textContent).toBe('cli-tools');
		expect(title.textContent).toBe('CLI tools');
		expect(slug.compareDocumentPosition(title) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
	});

	it('names the owner on another user\'s entry and reads its machines as theirs', () => {
		const owner = (i: ContextItem) => (i.user_id === 'bob' ? 'bob' : null);
		render([item({ id: 'a', name: 'mine' }), item({ id: 'b', name: 'theirs', user_id: 'bob' })], {
			owner,
			nameOn: (i: ContextItem) => () => (owner(i) ? "bob's machines" : 'My machines')
		});
		const row = (name: string) => document.querySelector(`[data-row="${name}"]`)!;
		expect(row('theirs').querySelector('[data-owner]')?.textContent?.trim()).toBe('bob');
		expect(row('theirs').querySelector('[data-pills]')?.textContent?.trim()).toBe("bob's machines");
		expect(row('mine').querySelector('[data-owner]')).toBeNull();
	});

	it('marks a rule that is always delivered', () => {
		render([
			item({ id: 'a', name: 'must', kind: 'rule', must_deliver: true }),
			item({ id: 'b', name: 'may', kind: 'rule' })
		]);
		expect(document.querySelector('[data-row="must"] [data-must]')).not.toBeNull();
		expect(document.querySelector('[data-row="may"] [data-must]')).toBeNull();
	});

	it('labels an untitled row by its slug alone', () => {
		render([item({ name: 'cli-tools', title: '' })]);
		const entry = document.querySelector('[data-row="cli-tools"] .c-entry');
		expect(entry?.querySelector('[data-slug]')?.textContent).toBe('cli-tools');
		expect(entry?.querySelector('[data-title]')).toBeNull();
		expect(entry?.querySelector('.entry')?.getAttribute('title')).toBe('cli-tools');
	});

	it('shows why an entry reaches the picked target', () => {
		render([item({ match: { ...emptyMatch(), groups: ['g-workers'] } })], { target: 'worker-1' });
		const why = document.querySelector('[data-why]');
		expect(why?.textContent?.trim()).toBe('Workers');
		expect(document.querySelector('th.c-ap')?.textContent).toBe('Applies via');
	});

	it('flips Enforced from the row without opening it', () => {
		const props = render([item({ kind: 'memory' })]);
		(document.querySelector('[role="switch"]') as HTMLElement).click();
		flushSync();
		expect(props.onenforce).toHaveBeenCalledWith(expect.objectContaining({ id: 'i-1' }), true);
		expect(props.onopen).not.toHaveBeenCalled();
	});

	it('offers no Enforced switch on a prompt', () => {
		render([item({ kind: 'prompt' })]);
		expect(document.querySelector('[role="switch"]')).toBeNull();
		expect(document.querySelector('td.c-enf')?.textContent).toContain('n/a');
	});

	it('opens a row on click and sorts by the clicked column', () => {
		const props = render([item({})]);
		(document.querySelector('[data-row="house-style"] .num') as HTMLElement).click();
		expect(props.onopen).toHaveBeenCalledWith('i-1');
		const entryHead = [...document.querySelectorAll('th button')].find((b) => b.textContent?.startsWith('Entry'));
		(entryHead as HTMLElement).click();
		flushSync();
		expect(document.querySelector('th[aria-sort="descending"]')?.textContent).toContain('Entry');
	});

	it('says so when nothing matches', () => {
		render([]);
		expect(document.body.textContent).toContain('Nothing matches.');
	});
});
