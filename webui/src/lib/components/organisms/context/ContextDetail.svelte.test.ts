// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ContextItem } from '@bindings/ContextItem';
import ContextDetail from './ContextDetail.svelte';
import { emptyMatch } from './context.logic';

vi.mock('$app/navigation', () => ({ goto: vi.fn(), beforeNavigate: vi.fn() }));
const create = vi.fn();
vi.mock('#lib/queries/index.ts', () => ({
	useContextActions: () => ({ create }),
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

function render(entry: ContextItem | null) {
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

describe('a new entry', () => {
	const press = (text: string) => {
		const button = [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === text);
		if (!button) throw new Error(`no button ${text}`);
		button.click();
		flushSync();
	};
	const type = (selector: string, value: string) => {
		const field = document.querySelector<HTMLInputElement | HTMLTextAreaElement>(selector);
		if (!field) throw new Error(`no field ${selector}`);
		field.value = value;
		field.dispatchEvent(new Event('input', { bubbles: true }));
		flushSync();
	};

	it('can be a prompt template', async () => {
		create.mockImplementation(async (spec) => item({ ...spec }));
		render(null);
		expect(document.body.textContent).toContain('Enforced');
		press('Prompt template');
		expect(document.body.textContent).not.toContain('Enforced');
		type('[data-detail-title]', 'Review a diff');
		type('textarea', 'Review {{cwd}}');
		press('Save');
		await vi.waitFor(() => expect(create).toHaveBeenCalledTimes(1));
		expect(create.mock.calls[0][0]).toMatchObject({ kind: 'prompt', name: 'review-a-diff', body: 'Review {{cwd}}' });
	});

	it('is a note unless said otherwise, and a stored entry keeps its kind', () => {
		render(null);
		press('Prompt template');
		press('Note');
		expect(document.body.textContent).toContain('Enforced');
		if (comp) unmount(comp);
		render(item({ kind: 'prompt' }));
		expect([...document.querySelectorAll('button')].some((b) => b.textContent?.trim() === 'Note')).toBe(false);
	});
});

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
