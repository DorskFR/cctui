// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ContextItem } from '@bindings/ContextItem';
import ContextDetail from './ContextDetail.svelte';
import { emptyMatch } from './context.logic';

vi.mock('$app/navigation', () => ({ goto: vi.fn(), beforeNavigate: vi.fn() }));
vi.mock('#lib/queries/index.ts', () => ({
	useContextActions: () => ({}),
	useContextRevisions: () => ({ data: [], isLoading: false })
}));

const item = (over: Partial<ContextItem>): ContextItem => ({
	id: 'i-1',
	user_id: 'alice',
	kind: 'memory',
	name: 'deploy-notes',
	title: 'Deploy notes',
	body: 'be terse',
	scope: 'user',
	scope_ref: null,
	match: emptyMatch(),
	tags: [],
	enabled: true,
	must_deliver: false,
	version: 1,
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

function render(entry: ContextItem) {
	comp = mount(ContextDetail, {
		target: document.body,
		props: {
			item: entry,
			world: { me: 'alice', machines: [], groups: [] },
			isAdmin: false,
			groups: [],
			owners: [],
			labels: [],
			harnesses: [],
			showMachines: false,
			showLabels: false,
			isGroup: () => false,
			name: (id: string) => id,
			labelName: (id: string) => id,
			summary: () => '',
			onclose: vi.fn(),
			onsaved: vi.fn(),
			ondeleted: vi.fn()
		}
	});
	flushSync();
}

function headerTexts(): string[] {
	const head = document.querySelector('[data-detail] .dh');
	if (!head) throw new Error('no detail header');
	const title = head.querySelector<HTMLInputElement>('[data-detail-title]');
	return [head.textContent ?? '', title?.value ?? '', title?.placeholder ?? ''];
}
const count = (texts: string[], needle: string) =>
	texts.reduce((n, t) => n + t.split(needle).length - 1, 0);

describe('ContextDetail header', () => {
	it('shows an untitled item by its slug once', () => {
		render(item({ title: '' }));
		expect(document.querySelector('[data-detail-slug]')?.textContent).toBe('deploy-notes');
		expect(count(headerTexts(), 'deploy-notes')).toBe(1);
		const title = document.querySelector<HTMLInputElement>('[data-detail-title]');
		expect(title?.value).toBe('');
		expect(title?.placeholder).toBe('Title (optional: the slug stands in)');
	});

	it('shows a titled item by slug and title', () => {
		render(item({}));
		const head = document.querySelector('[data-detail] .dh');
		expect(head?.querySelector('h2')?.textContent).toBe('deploy-notes');
		const title = head?.querySelector<HTMLInputElement>('input[aria-label="Title"]');
		expect(title?.value).toBe('Deploy notes');
		expect(title?.placeholder).toBe('Title (optional: the slug stands in)');
		expect(count([head?.textContent ?? '', title?.value ?? '', title?.placeholder ?? ''], 'deploy-notes')).toBe(1);
	});
});
