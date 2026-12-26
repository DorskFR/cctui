// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, unmount } from 'svelte';
import type { GuardStepState } from '@bindings/GuardStepState';
import GuardStepChip from './GuardStepChip.svelte';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const step = (over: Partial<GuardStepState> = {}): GuardStepState => ({
	step: 2,
	title: 'Implement',
	allowed: 'all-read, Bash',
	disallowed: 'remote-write',
	transitions: [3, 5],
	exit: true,
	...over
});

const open = (props: Record<string, unknown>) => {
	comp = mount(GuardStepChip, { target: document.body, props: { step: step(), ...props } as never });
	flushSync();
	const root = document.querySelector<HTMLElement>('[data-journey="head-guard"]');
	if (!root) throw new Error('chip not rendered');
	return root;
};
const text = (el: Element) => el.textContent?.replace(/\s+/g, ' ').trim() ?? '';

describe('GuardStepChip', () => {
	it('shows the step with its title and the valid targets plus exit', () => {
		const root = open({ ontransition: () => {} });
		expect(text(root.querySelector('.label')!)).toBe('⛨ Step 2 · Implement');
		expect(root.getAttribute('title')).toContain('all-read, Bash');
		const options = [...root.querySelectorAll('option')].map((o) => o.value);
		expect(options).toEqual(['3', '5', 'exit']);
		expect(root.querySelector<HTMLSelectElement>('select')?.value).toBe('3');
	});

	it('asks for the picked target and nothing else', () => {
		const asked: string[] = [];
		const root = open({ ontransition: (s: string) => void asked.push(s) });
		const select = root.querySelector<HTMLSelectElement>('select')!;
		const pick = [...select.options].find((o) => o.value === 'exit')!;
		pick.selected = true;
		// The DOM shim cannot match `option:checked`, which Svelte's select binding reads.
		const nativeQuery = select.querySelector.bind(select);
		select.querySelector = ((q: string) =>
			q === ':checked' ? pick : nativeQuery(q)) as typeof select.querySelector;
		select.dispatchEvent(new Event('change', { bubbles: true }));
		flushSync();
		root.querySelector<HTMLButtonElement>('button')!.click();
		expect(asked).toEqual(['exit']);
	});

	it('is read-only without a handler, when disabled, and once exited', () => {
		expect(open({}).querySelector('select')).toBeNull();
		document.body.innerHTML = '';
		if (comp) unmount(comp);

		const busy = open({ disabled: true, ontransition: vi.fn() });
		expect(busy.querySelector<HTMLSelectElement>('select')?.disabled).toBe(true);
		expect(busy.querySelector<HTMLButtonElement>('button')?.disabled).toBe(true);
		document.body.innerHTML = '';
		if (comp) unmount(comp);

		const exited = open({ step: step({ step: -1, title: 'unknown', transitions: [] }), ontransition: vi.fn() });
		expect(text(exited.querySelector('.label')!)).toBe('⛨ Guard: exited');
		expect(exited.querySelector('select')).toBeNull();
	});

	it('says what the guard does about the tools', () => {
		const shown = [undefined, 'binds', 'watches', 'unchecked', 'unknown'].map((tools) => {
			const root = open({ step: step({ tools } as Partial<GuardStepState>) });
			const got = [text(root.querySelector('.tools') ?? document.createElement('i')), root.getAttribute('title')?.split('\n')[1]];
			unmount(comp!);
			comp = null;
			document.body.innerHTML = '';
			return got;
		});
		expect(shown).toEqual([
			['', undefined],
			['enforced', 'The guard refuses a tool or command that the step forbids.'],
			['watched', 'The guard writes down which tools and commands the step forbids, and they run all the same.'],
			['unchecked', 'The session used tools and the guard was not asked: what the step allows and forbids has no effect.'],
			['not known', 'The session was not seen to run a command or change a file yet, so nobody can tell whether the guard is asked.']
		]);
		const exited = open({ step: step({ step: -1, tools: 'watches' }) });
		expect(exited.querySelector('.tools')).toBeNull();
	});

	it('opens the list of refused calls, and is unchanged without any', () => {
		const onrefusals = vi.fn();
		const plain = open({ step: step({ tools: 'watches' }), onrefusals });
		expect(plain.querySelector('button')).toBeNull();
		expect(text(plain.querySelector('.tools')!)).toBe('watched');
		unmount(comp!);
		document.body.innerHTML = '';

		const counts = (binds: boolean, refused: number) => ({
			calls: { binds, steps: [{ step: 1, title: '', allowed: '', judged: 30, refused }], refused: [] }
		});
		expect(text(open({ step: step(counts(true, 0)), onrefusals }))).toBe('⛨ Step 2 · Implement');
		unmount(comp!);
		document.body.innerHTML = '';
		const watched = open({ step: step(counts(false, 21)), onrefusals });
		expect(text(watched.querySelector('.tools')!)).toBe('21 would be refused');
		watched.querySelector('button')!.click();
		expect(onrefusals).toHaveBeenCalledOnce();
		unmount(comp!);
		document.body.innerHTML = '';
		const ended = open({ step: step({ step: -1, ...counts(true, 2) }), onrefusals });
		expect(text(ended.querySelector('.tools')!)).toBe('2 refused');
	});

	it('is short where there is no room, and always opens the rest', () => {
		const onrefusals = vi.fn();
		const props = { compact: true, ontransition: vi.fn(), onrefusals };
		const root = open({ step: step({ tools: 'watches' }), ...props });
		expect(text(root)).toBe('⛨ 2');
		expect(root.querySelector('select')).toBeNull();
		root.querySelector('button')!.click();
		expect(onrefusals).toHaveBeenCalledOnce();
		unmount(comp!);
		document.body.innerHTML = '';
		const calls = { binds: false, steps: [{ step: 1, title: '', allowed: '', judged: 30, refused: 21 }], refused: [] };
		const counted = open({ step: step({ tools: 'watches', calls }), ...props });
		expect(text(counted)).toBe('⛨ 2 21');
		expect(counted.querySelector('button')?.getAttribute('aria-label')).toBe(
			'Step 2 · Implement, watched, 21 would be refused'
		);
	});

	it('names an untitled step by number alone', () => {
		const root = open({ step: step({ title: '' }) });
		expect(text(root.querySelector('.label')!)).toBe('⛨ Step 2');
	});
});
