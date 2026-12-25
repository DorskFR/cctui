// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { QueryClient } from '@tanstack/svelte-query';
import { afterEach, expect, it, vi } from 'vitest';
import Host from './SpawnContextRow.host.test.svelte';

vi.mock('#lib/queries/index.ts', async () => {
	const { createQuery } = await import('@tanstack/svelte-query');
	const item = (id: string, name: string) => ({
		id,
		name,
		title: name,
		kind: 'memory',
		enabled: true,
		tags: []
	});
	return {
		useContextItems: () =>
			createQuery(() => ({
				queryKey: ['context'],
				queryFn: async () => [item('id-pin', 'pinned'), item('id-a', 'mem-a')]
			})),
		useResolvedContext: (coords: () => Record<string, unknown>) =>
			createQuery(() => {
				const c = coords();
				return {
					queryKey: ['context', 'resolve', c.adapter],
					queryFn: async () => {
						resolves++;
						asked = c;
						return { rules: resolvedRules, memories: [item('id-a', 'mem-a')], dropped, total_bytes: 17906, max_bytes: 16384 };
					}
				};
			})
	};
});

let resolves = 0;
let asked: Record<string, unknown> | undefined;
let resolvedRules: { id: string; name: string; title: string; kind: string }[] = [];
let dropped: typeof resolvedRules = [];
let component: ReturnType<typeof mount> | undefined;
afterEach(() => {
	if (component) unmount(component);
	component = undefined;
	document.body.innerHTML = '';
	resolves = 0;
	asked = undefined;
	resolvedRules = [];
	dropped = [];
});

it('counts and lists every resolved rule, an untitled one under its slug', async () => {
	const rule = (name: string, title = name) => ({ id: `r-${name}`, name, title, kind: 'rule' });
	resolvedRules = [
		rule('all-machines', 'All machines'),
		rule('claude-only'),
		rule('in-dir', 'Repo rule'),
		rule('labelled'),
		rule('on-group', 'Group rule'),
		rule('on-machine'),
		rule('untitled', '')
	];
	component = mount(Host, {
		target: document.body,
		props: { client: new QueryClient(), onready: () => {} }
	});
	const toggle = await vi.waitFor(() => {
		const t = document.querySelector<HTMLButtonElement>('[data-rules-count]');
		if (!t) throw new Error('no rules toggle yet');
		return t;
	});
	expect(asked).toEqual({ machine_id: 'm-1', working_dir: '/repo', labels: [], adapter: 'codex' });
	expect(toggle.dataset.rulesCount).toBe('7');
	expect(toggle.textContent?.trim()).toBe('7 rules apply');
	expect(document.querySelectorAll('[data-rule]')).toHaveLength(0);

	toggle.click();
	flushSync();
	const badges = [...document.querySelectorAll<HTMLElement>('[data-rule]')];
	expect(badges.map((b) => b.dataset.rule)).toEqual(resolvedRules.map((r) => r.name));
	expect(badges.map((b) => b.textContent?.trim())).toEqual([
		'All machines',
		'claude-only',
		'Repo rule',
		'labelled',
		'Group rule',
		'on-machine',
		'untitled'
	]);
}, 15_000);

it('leaves a matching memory unchecked and settles with a profile selected', async () => {
	const errors: string[] = [];
	const onError = (e: ErrorEvent) => errors.push(String(e.error ?? e.message));
	window.addEventListener('error', onError);
	let form!: { context_items: string[]; pins: string[] };
	try {
		component = mount(Host, {
			target: document.body,
			props: { client: new QueryClient(), onready: (f) => (form = f) }
		});
		await vi.waitFor(() => expect(form.pins).toEqual(['pinned']));
		await vi.waitFor(() => expect(resolves).toBeGreaterThan(0));
		await new Promise((r) => setTimeout(r, 20));
		flushSync();
	} finally {
		window.removeEventListener('error', onError);
	}
	expect(errors).toEqual([]);
	expect(form.context_items).toEqual([]);
	expect(form.pins).toEqual(['pinned']);
}, 15_000);

it('says which rules do not fit before the session starts', async () => {
	resolvedRules = [{ id: 'r-a', name: 'a', title: 'A', kind: 'rule' }];
	dropped = [{ id: 'r-w', name: 'when-to-act', title: 'When to act', kind: 'rule' }];
	component = mount(Host, {
		target: document.body,
		props: { client: new QueryClient(), onready: () => {} }
	});
	const toggle = await vi.waitFor(() => {
		const t = document.querySelector<HTMLButtonElement>('[data-rules-count]');
		if (!t) throw new Error('no rules toggle yet');
		return t;
	});
	expect(toggle.textContent?.replace(/\s+/g, ' ').trim()).toBe('1 rules apply · 1 left out');
	toggle.click();
	flushSync();
	const out = document.querySelector('[data-dropped="when-to-act"]');
	expect(out?.textContent).toContain('When to act');
	expect(out?.getAttribute('title')).toContain('17.5 KB');
});
