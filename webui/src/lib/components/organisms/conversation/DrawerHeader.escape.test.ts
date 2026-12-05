// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { escapeHeldByLayer, OPEN_LAYER } from './DrawerHeader.svelte';
import { runHeaderKey } from './headerKeys';
import header from './DrawerHeader.svelte?raw';
import menu from './DrawerMenu.svelte?raw';

afterEach(() => {
	vi.restoreAllMocks();
	document.body.innerHTML = '';
});

const escKey = (init: KeyboardEventInit = {}) =>
	new KeyboardEvent('keydown', { key: 'Escape', cancelable: true, ...init });

// happy-dom matches neither :popover-open nor :modal.
function openLayer(el: Element) {
	const real = document.querySelector.bind(document);
	vi.spyOn(document, 'querySelector').mockImplementation((sel: string) => (sel === OPEN_LAYER ? el : real(sel)));
}

function pressOnHeader(e: KeyboardEvent) {
	const close = vi.fn();
	if (!escapeHeldByLayer(e)) {
		runHeaderKey(
			e,
			{ active: true, renaming: false, archived: false, canSearch: false, archiveShortcut: false },
			{ onstoparchive: () => {}, onescapeaction: close }
		);
	}
	return close;
}

describe('drawer header Escape guard', () => {
	it('leaves the drawer open while the ⋯ menu is open', () => {
		const panel = document.createElement('div');
		panel.setAttribute('popover', 'auto');
		document.body.append(panel);
		openLayer(panel);
		expect(pressOnHeader(escKey())).not.toHaveBeenCalled();
	});

	it('leaves the drawer open while a modal dialog is open', () => {
		const dialog = document.createElement('dialog');
		document.body.append(dialog);
		openLayer(dialog);
		expect(pressOnHeader(escKey())).not.toHaveBeenCalled();
	});

	it('leaves the drawer open when a layer already took the Escape', () => {
		const e = escKey();
		e.preventDefault();
		expect(pressOnHeader(e)).not.toHaveBeenCalled();
	});

	it('closes the drawer when nothing is open', () => {
		const closed = document.createElement('div');
		closed.setAttribute('popover', 'auto');
		document.body.append(closed);
		expect(escapeHeldByLayer(escKey())).toBe(false);
		expect(pressOnHeader(escKey())).toHaveBeenCalledOnce();
	});

	it('matches the library open-layer query and ignores manual popovers like tooltips', () => {
		expect(OPEN_LAYER).toBe('[popover]:not([popover="manual"]):popover-open, dialog:modal');
	});

	it('gates the window handler on the guard before any header chord runs', () => {
		const fn = header.slice(header.indexOf('function onWinKey'));
		const guard = fn.indexOf("if (e.key === 'Escape' && escapeHeldByLayer(e)) return;");
		expect(guard).toBeGreaterThan(-1);
		expect(guard).toBeLessThan(fn.indexOf('runHeaderKey('));
		expect(header).toContain('<svelte:window onkeydown={onWinKey} />');
	});

	it('leaves Escape to the kit: no capture handler closing header popovers', () => {
		expect(header).not.toContain('onkeydowncapture');
		expect(header).not.toContain('ownPopover');
		expect(header).not.toContain('hidePopover');
	});
});

describe('drawer ⋯ trigger touch target', () => {
	it('relies on the kit hit area, with no local slab or positioning', () => {
		expect(menu).not.toContain('.mtrig::after');
		expect(menu).not.toContain('style="position: relative"');
	});
});
