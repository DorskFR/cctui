// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushSync, mount, tick, unmount, type ComponentProps } from 'svelte';
import SessionSectionHeader from './SessionSectionHeader.svelte';

let comp: ReturnType<typeof mount> | null = null;
function reset() {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
}
afterEach(reset);

type Props = ComponentProps<typeof SessionSectionHeader>;

function render(over: Partial<Props> = {}) {
	const props = {
		label: 'Completed',
		count: 2,
		sort: 'activity',
		sortDir: 'desc',
		onsort: () => {},
		hidden: false,
		ontogglehidden: () => {},
		...over
	} as Props;
	comp = mount(SessionSectionHeader, { target: document.body, props });
	flushSync();
}

const archiveButton = () =>
	document.querySelector<HTMLButtonElement>('[data-testid="archive-section"]');

describe('SessionSectionHeader', () => {
	it('shows the archive control only when a handler is given, and it names the section', () => {
		render();
		expect(archiveButton()).toBeNull();
		unmount(comp!);
		comp = null;
		document.body.innerHTML = '';

		const onarchive = vi.fn();
		render({ onarchive });
		const btn = archiveButton();
		expect(btn).not.toBeNull();
		expect(btn?.getAttribute('title')).toContain('Completed');
		btn?.click();
		expect(onarchive).toHaveBeenCalledTimes(1);
	});

	it('pluralises the session count it renders', () => {
		const wide = vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(1200);
		try {
			render({ count: 1 });
			expect(document.body.textContent).toMatch(/\b1 session\b/);
			reset();
			render({ count: 3 });
			expect(document.body.textContent).toMatch(/\b3 sessions\b/);
		} finally {
			wide.mockRestore();
		}
	});

	it('disables the archive control for an empty section', () => {
		render({ onarchive: () => {}, count: 0 });
		expect(archiveButton()?.disabled).toBe(true);
	});

	it('the eye toggle reports back and reflects the hidden state', () => {
		const ontogglehidden = vi.fn();
		render({ ontogglehidden, hidden: true });
		const eye = [...document.querySelectorAll('button')].find((b) =>
			b.getAttribute('title')?.startsWith('Show')
		);
		expect(eye).toBeDefined();
		eye?.click();
		expect(ontogglehidden).toHaveBeenCalledTimes(1);
	});

	it('the sort trigger names the active field and the direction', () => {
		const wide = vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(1200);
		try {
			render({ sort: 'name', sortDir: 'asc' });
			expect(document.body.textContent).toContain('Sort: Name');
			expect(document.querySelector('[aria-label="Ascending"]')).not.toBeNull();
		} finally {
			wide.mockRestore();
		}
	});

	it('a tight row keeps only the labelled direction icon on the sort trigger', () => {
		const narrow = vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(120);
		try {
			render({ sort: 'name', sortDir: 'desc' });
			expect(document.body.textContent).not.toContain('Sort:');
			expect(document.querySelector('[aria-label="Descending"]')).not.toBeNull();
		} finally {
			narrow.mockRestore();
		}
	});

	// happy-dom implements no Popover API, so the panel neither fires its own
	// toggle (leaving the items unrendered) nor answers the hidePopover() that
	// Menu calls before an item's onselect.
	async function openMenu() {
		const panel = document.querySelector('[popover]') as
			| (HTMLElement & { hidePopover?: () => void })
			| null;
		expect(panel).not.toBeNull();
		if (panel && typeof panel.hidePopover !== 'function') panel.hidePopover = () => {};
		const toggle = new Event('toggle') as Event & { newState: string };
		toggle.newState = 'open';
		panel?.dispatchEvent(toggle);
		await tick();
	}

	it('picking a field from the menu reports that field', async () => {
		const onsort = vi.fn();
		render({ onsort });
		await openMenu();
		const created = [
			...document.querySelectorAll('[role="menuitem"], [role="menuitemcheckbox"]')
		].find((el) => el.textContent?.includes('Created')) as HTMLElement | undefined;
		expect(created).toBeDefined();
		created?.click();
		flushSync();
		expect(onsort).toHaveBeenCalledWith('created');
	});
});
