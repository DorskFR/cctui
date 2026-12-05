// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

type Nav = {
	type: string;
	to: { url: URL } | null;
	willUnload: boolean;
	delta?: number;
	cancel: () => void;
};

const nav = vi.hoisted(() => ({
	guards: [] as ((n: Nav) => void)[],
	goto: vi.fn(async () => {})
}));
vi.mock('$app/navigation', () => ({
	beforeNavigate: (fn: (n: Nav) => void) => nav.guards.push(fn),
	goto: nav.goto
}));

const { default: SaveBar } = await import('./SaveBar.svelte');

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	nav.guards = [];
	document.body.innerHTML = '';
	vi.clearAllMocks();
});

function render(props: Record<string, unknown>) {
	const p = $state({ dirty: false, onsave: vi.fn(), ondiscard: vi.fn(), ...props });
	comp = mount(SaveBar, { target: document.body, props: p });
	flushSync();
	return p;
}

const bar = () => document.querySelector('[data-journey="save-bar"]');
const button = (label: string) =>
	[...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === label);

function attempt(over: Partial<Nav> = {}) {
	const n: Nav = {
		type: 'link',
		to: { url: new URL('/accounts', location.origin) },
		willUnload: false,
		cancel: vi.fn(),
		...over
	};
	for (const g of nav.guards) g(n);
	flushSync();
	return n;
}

describe('SaveBar', () => {
	it('stays out of the way while nothing is unsaved', () => {
		render({});
		expect(bar()).toBeNull();
		const n = attempt();
		expect(n.cancel).not.toHaveBeenCalled();
	});

	it('shows the change count with Save and Discard once something changed', () => {
		const p = render({ dirty: true, changes: 3 });
		expect(bar()?.textContent).toContain('3');
		button('Save')?.click();
		button('Discard')?.click();
		expect(p.onsave).toHaveBeenCalledOnce();
		expect(p.ondiscard).toHaveBeenCalledOnce();
	});

	it('disables Save while the form is invalid or saving', () => {
		render({ dirty: true, invalid: true });
		expect(button('Save')?.disabled).toBe(true);
	});

	it('holds an in-app navigation behind the unsaved-changes prompt and resumes it on confirm', async () => {
		render({ dirty: true });
		const n = attempt({ to: { url: new URL('/accounts/a1', location.origin) } });
		expect(n.cancel).toHaveBeenCalledOnce();
		expect(document.querySelector('dialog[open]')?.textContent).toContain('Discard unsaved changes?');

		button('Leave without saving')?.click();
		await Promise.resolve();
		expect(nav.goto).toHaveBeenCalledWith(new URL('/accounts/a1', location.origin));
	});

	it('keeps the user on the page when they choose to stay', () => {
		render({ dirty: true });
		attempt();
		button('Keep editing')?.click();
		flushSync();
		expect(nav.goto).not.toHaveBeenCalled();
		expect(document.querySelector('dialog[open]')).toBeNull();
		expect(bar()).not.toBeNull();
	});

	it('cancels a reload so the browser asks, without the in-app prompt', () => {
		render({ dirty: true });
		const n = attempt({ type: 'leave', to: null, willUnload: true });
		expect(n.cancel).toHaveBeenCalledOnce();
		expect(document.querySelector('dialog[open]')).toBeNull();
	});

	it('lets navigations the editor survives through', () => {
		render({ dirty: true, stays: (to: URL) => to.pathname.startsWith('/accounts/a1/providers/p1') });
		const n = attempt({ to: { url: new URL('/accounts/a1/providers/p1/limits', location.origin) } });
		expect(n.cancel).not.toHaveBeenCalled();
	});
});

describe('SaveBar after leaving', () => {
	it('lets the confirmed back step through instead of asking again', () => {
		const go = vi.spyOn(history, 'go').mockImplementation(() => {});
		render({ dirty: true });
		attempt({ type: 'popstate', delta: -1 });
		button('Leave without saving')?.click();
		flushSync();
		expect(go).toHaveBeenCalledWith(-1);
		const replay = attempt({ type: 'popstate', delta: -1 });
		expect(replay.cancel).not.toHaveBeenCalled();
		go.mockRestore();
	});
});
