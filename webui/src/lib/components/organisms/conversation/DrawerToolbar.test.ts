// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mount, unmount } from 'svelte';
import DrawerToolbar from './DrawerToolbar.svelte';
import toolbarSource from './DrawerToolbar.svelte?raw';
import lineSource from './LineActions.svelte?raw';
import headerSource from './DrawerHeader.svelte?raw';
import { allFilter } from './filters';
import { panelItems } from './toolbarPanels';
import type { ViewOpts } from './types';
import type { MessagePin } from '@bindings/MessagePin';

const flush = () => new Promise((r) => setTimeout(r, 0));

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const view = (): ViewOpts =>
	({
		msgFilter: allFilter(true),
		prettyJson: true,
		prettyDiff: true,
		prettyTables: true,
		paneWidth: null
	}) as ViewOpts;

const pin = (seq: number): MessagePin => ({
	session_id: 's1',
	seq,
	message_id: null,
	note: null,
	created_at: '2026-01-01T00:00:00Z'
});

async function render(extra: Record<string, unknown> = {}) {
	comp = mount(DrawerToolbar, {
		target: document.body,
		props: {
			view: view(),
			autoApprove: false,
			ontoggleAuto: vi.fn(),
			onjumpseq: vi.fn(),
			onunpin: vi.fn(),
			...extra
		}
	});
	await flush();
	return document.querySelector('.toolbar') as HTMLElement;
}

describe('wrap-up bookmark shortcut', () => {
	it('is gone from the toolbar', () => {
		expect(toolbarSource).not.toContain('onbookmarkwrapup');
		expect(toolbarSource).not.toContain('bookmarks_toolbar');
	});
});

describe('popover triggers match their sibling toggles', () => {
	it('renders both triggers as the kit Toggle chip itself', async () => {
		const bar = await render();
		const triggers = [...bar.querySelectorAll('[data-tsu="Popover"]')];
		expect(triggers.length).toBe(2);
		for (const t of triggers) {
			expect(t.classList.contains('toggle')).toBe(true);
			expect(t.classList.contains('trigger-toggle')).toBe(true);
			expect(t.classList.contains('bare')).toBe(false);
		}
		// Filters rides with the pill quick chips; Pins with the square toggles.
		expect(triggers[0].classList.contains('pill')).toBe(true);
		expect(triggers[1].classList.contains('pill')).toBe(false);
	});

	it('keeps no local chip chrome to drift from the kit Toggle', () => {
		expect(toolbarSource).not.toContain(':global(');
		expect(toolbarSource).not.toContain('toolbar-chip');
		expect(toolbarSource).not.toContain('\t.chip {');
	});

	it('drops the ad-hoc override string and the local label span', () => {
		expect(toolbarSource).not.toContain('chipTrigger');
		expect(toolbarSource).not.toContain('chip-label');
		expect(toolbarSource).not.toContain('--pop-trigger-');
		expect(toolbarSource).not.toContain('--pop-box');
	});
});

describe('quick filter pills', () => {
	it('tint each pill with its role colour and mark the on ones with a check', async () => {
		expect(toolbarSource).toContain("assistant: 'var(--role-assistant)'");
		expect(toolbarSource).toContain("user: 'var(--role-user)'");
		expect(toolbarSource).toContain("tools: 'var(--role-tool)'");
		const bar = await render({
			view: { ...view(), msgFilter: { ...allFilter(true), user: false } }
		});
		const quick = [...bar.querySelectorAll<HTMLElement>('[data-journey="quick"]')];
		expect(quick.length).toBe(3);
		for (const q of quick) {
			expect(q.classList.contains('tone-neutral'), q.textContent ?? '').toBe(false);
			expect(q.getAttribute('style'), q.textContent ?? '').toContain('--accent: var(--role-');
			const on = q.getAttribute('aria-pressed') === 'true';
			expect(!!q.querySelector('svg[data-tsu="Icon"]'), q.textContent ?? '').toBe(on);
		}
		expect(quick.some((q) => q.getAttribute('aria-pressed') === 'false')).toBe(true);
	});
});

describe('pin glyph', () => {
	it('uses the kit pin icon, not a star, in the toolbar', async () => {
		const bar = await render();
		const chips = [...bar.querySelectorAll('[data-tsu="Popover"]')];
		const pinChip = chips[chips.length - 1];
		expect(pinChip.textContent).not.toContain('★');
		expect(pinChip.querySelector('svg[data-tsu="Icon"]')).not.toBeNull();
	});

	it('renders outline when there are no pins and filled once there are', async () => {
		let bar = await render();
		let icon = [...bar.querySelectorAll('[data-tsu="Popover"] svg')].pop() as SVGElement;
		expect(icon.getAttribute('fill')).toBe('none');

		if (comp) unmount(comp);
		document.body.innerHTML = '';
		bar = await render({ pins: [pin(3)] });
		icon = [...bar.querySelectorAll('[data-tsu="Popover"] svg')].pop() as SVGElement;
		expect(icon.getAttribute('fill')).toBe('currentColor');
	});

	it('uses the same icon for the per-message action', () => {
		expect(lineSource).not.toContain("pinned ? '★' : '☆'");
		expect(lineSource).toMatch(/icon="pin"\s+filled=\{pinned\}\s+pressed=\{pinned\}/);
	});
});

describe('panels menu', () => {
	const demo = { id: 'demo', label: 'yubisashi', icon: 'eye' as const, open: false, onselect: vi.fn() };

	it('is absent with no terminal handler and no plugin', async () => {
		const bar = await render({});
		expect(bar.querySelector('[data-journey="panels"]')).toBeNull();
		expect(bar.querySelector('[data-journey="terminal"]')).toBeNull();
	});

	it('replaces the inline terminal and plugin toggles with one labelled trigger', async () => {
		const bar = await render({ ontoggleTerminal: vi.fn(), plugins: [demo] });
		const trigger = bar.querySelector('.behbar [data-journey="panels"]') as HTMLElement;
		expect(trigger).not.toBeNull();
		expect(trigger.querySelector('.wide')?.textContent).toBe('Panels');
		expect(bar.querySelector('.behbar > [data-journey="terminal"], .behbar > [data-journey="plugin"]')).toBeNull();
	});

	it('lists the terminal first, then each plugin pane, pressed while open', () => {
		const toggle = vi.fn();
		const items = panelItems({ open: true, toggle }, [demo]);
		expect(items.map((i) => i.label)).toEqual(['Terminal', 'yubisashi']);
		expect(items.map((i) => i.pressed)).toEqual([true, false]);
		expect(items[0].attrs?.['data-journey']).toBe('terminal');
		expect(items[1].attrs?.['data-plugin']).toBe('demo');
		items[0].onselect?.();
		expect(toggle).toHaveBeenCalledOnce();
		items[1].onselect?.();
		expect(demo.onselect).toHaveBeenCalledOnce();
	});

	it('drops the terminal row without a terminal', () => {
		expect(panelItems(null, [demo]).map((i) => i.label)).toEqual(['yubisashi']);
		expect(panelItems(null, [])).toEqual([]);
	});
});

describe('single-row toolbar', () => {
	it('has no format toggles, no diagnose and no mobile tabs', async () => {
		const bar = await render({});
		expect(bar.textContent).not.toMatch(/JSON|Diff|Tables|Diagnose/);
		expect(bar.querySelector('[data-journey="mobile-panel"]')).toBeNull();
		expect(toolbarSource).not.toContain('mobilePanel');
	});

	it('shows auto-approve as a switch that names its state', async () => {
		const ontoggleAuto = vi.fn();
		let bar = await render({ ontoggleAuto });
		const sw = bar.querySelector('[data-journey="auto-approve"]') as HTMLElement;
		expect(sw.getAttribute('role')).toBe('switch');
		expect(bar.textContent).toContain('Auto-approve: off');
		expect(bar.textContent).not.toContain('⚡');
		sw.click();
		expect(ontoggleAuto).toHaveBeenCalledOnce();

		if (comp) unmount(comp);
		document.body.innerHTML = '';
		bar = await render({ autoApprove: true });
		expect(bar.textContent).toContain('Auto-approve: on');
	});

	it('shows how many categories are hidden next to the filter icon', async () => {
		const bar = await render({
			view: { ...view(), msgFilter: { ...allFilter(true), thinking: false, marker: false } }
		});
		const trigger = bar.querySelector('[data-journey="filter-menu"]') as HTMLElement;
		expect(trigger.querySelector('svg')).toBeTruthy();
		expect(trigger.querySelector('.narrow')?.textContent).toBe('2');
	});
});

describe('drawer toolbar sizing', () => {
	const css = toolbarSource.slice(toolbarSource.indexOf('<style>'));

	it('switches form on the bar width, not the viewport', () => {
		expect(css).toContain('container: drawer-toolbar / inline-size');
		expect(css).toContain('@container drawer-toolbar (max-width: 1000px)');
		expect(css).not.toContain('@media');
	});

	it('drops the labels in the compact form and right-aligns the behaviour group at every width', () => {
		const q = css.slice(css.indexOf('@container drawer-toolbar'));
		const body = q.slice(0, q.indexOf('\n\t}'));
		expect(body).toContain('.wide {');
		expect(body).toContain('.narrow {');
		expect(body).not.toContain('margin-left: auto');
		expect(css.slice(0, css.indexOf('@container'))).toContain('margin-left: auto;');
	});

	it('never lets auto-approve or pins be the group that clips', () => {
		expect(css).toMatch(/\.behbar \{\n\t\tflex: none;/);
		const tag = css.slice(css.indexOf('.tagbar {'));
		const body = tag.slice(0, tag.indexOf('}'));
		expect(body).toContain('min-width: 0');
		expect(body).toContain('overflow: hidden');
	});

	it('pins every control in the bar to one height', () => {
		expect(css).toContain('--bar-ctl-h: 24px');
		expect(toolbarSource).toContain(
			"const CTL = 'height:var(--bar-ctl-h);box-sizing:border-box;padding-block:0;line-height:1'"
		);
		expect(toolbarSource).not.toContain('const TRIG');
	});

	it('gives every chip and trigger the same box construction', () => {
		const toggles = toolbarSource.match(/<Toggle\b[\s\S]*?>/g) ?? [];
		expect(toggles.length).toBeGreaterThanOrEqual(1);
		for (const t of toggles) expect(t, t.slice(0, 60)).toMatch(/\$\{CTL\}|style=\{CTL\}/);
		const triggers = toolbarSource.match(/<Popover[\s\S]*?>/g) ?? [];
		expect(triggers.length).toBe(2);
		for (const p of triggers) expect(p).toContain('variant="toggle"');
		for (const p of triggers) expect(p).toContain('style={CTL}');
		const panels = toolbarSource.slice(toolbarSource.indexOf('<Menu'), toolbarSource.indexOf('</Menu>'));
		expect(panels).toContain('variant="toggle"');
		expect(panels).toContain('style={CTL}');
	});

	it('stays one row on a phone: the quick chips fold into the filter dots', () => {
		expect(css).not.toContain('flex-wrap: wrap');
		const q = css.slice(css.indexOf('@container drawer-toolbar (max-width: 32rem)'));
		const body = q.slice(0, q.indexOf('\n\t}\n'));
		expect(body).toMatch(/\.quickset \{\s*display: none;/);
		expect(body).toMatch(/\.dots \{\s*display: inline-flex;/);
		const tiny = css.slice(css.indexOf('@container drawer-toolbar (max-width: 25rem)'));
		expect(tiny.slice(0, tiny.indexOf('\n\t}\n'))).toMatch(/\.autolbl \{\s*display: none;/);
	});

	it('marks each quick group on the filter trigger: filled shown, hollow hidden, dashed partial', async () => {
		const bar = await render({
			view: { ...view(), msgFilter: { ...allFilter(true), user: false, tool: false } }
		});
		const dots = [...bar.querySelectorAll<HTMLElement>('[data-journey="filter-menu"] .dot')];
		expect(dots).toHaveLength(3);
		expect(dots.map((d) => d.classList.contains('on'))).toEqual([true, false, false]);
		expect(dots.map((d) => d.classList.contains('part'))).toEqual([false, false, true]);
		expect(dots.map((d) => d.style.getPropertyValue('--tint'))).toEqual([
			'var(--role-assistant)',
			'var(--role-user)',
			'var(--role-tool)'
		]);
	});

	it('toggles auto-approve from its visible label too', async () => {
		const ontoggleAuto = vi.fn();
		const bar = await render({ ontoggleAuto });
		const label = bar.querySelector('label.auto') as HTMLLabelElement;
		expect(label.querySelector('[data-journey="auto-approve"]')).not.toBeNull();
		expect(label.querySelector('.autolbl')?.textContent).toBe('Auto-approve: off');
		expect(bar.querySelector('[data-journey="auto-approve"]')?.getAttribute('aria-label')).toBe('Auto-approve: off');
	});

	it('matches the two chip icons in size', () => {
		expect(toolbarSource).toContain('<Icon name="filter" size={12} />');
		expect(toolbarSource).toContain('<Icon name="pin" size={12}');
	});

	it('keeps auto-approve and pins named and right-aligned', () => {
		expect(toolbarSource).toContain('title={m.conversation_auto_approve_title()}');
		expect(toolbarSource).toContain('label={m.conversation_pins_aria()}');
		// Shape-independent: the hit stepper left this rule, so `margin-left` is no
		// longer its first declaration — what matters is that the group still
		// right-aligns.
		const behbarRules = css
			.split('.behbar {')
			.slice(1)
			.map((r) => r.slice(0, r.indexOf('}')));
		expect(behbarRules.length).toBeGreaterThan(0);
		expect(behbarRules.some((r) => r.includes('margin-left: auto;'))).toBe(true);
	});

	it('adds no :global override', () => {
		expect(toolbarSource).not.toContain(':global(');
	});
});

describe('plugin pane toggles', () => {
	const plugin = (open = false, onselect = vi.fn()) => ({
		id: 'demo',
		label: 'yubisashi',
		icon: 'eye' as const,
		open,
		onselect
	});

	it('open the Panels menu instead of riding the bar', async () => {
		const bar = await render({ plugins: [plugin(false)] });
		expect(bar.querySelector('[data-journey="panels"]')).not.toBeNull();
		expect(bar.querySelector('.behbar > [data-journey="plugin"]')).toBeNull();
	});

	it('read as pressed while the pane is open', () => {
		expect(panelItems(null, [plugin(true)])[0].pressed).toBe(true);
	});

	// The header does import `#lib/plugins/*` for the per-session issue slot, so
	// this guards the pane list and the toggle specifically, not the substring.
	it('render nowhere else: the header lost its copy', () => {
		expect(headerSource).not.toContain('data-journey="plugin"');
		expect(headerSource).not.toContain('PluginButton');
		expect(headerSource).not.toMatch(/^\s*plugins[,:=]/m);
		expect(headerSource).not.toMatch(/\{#each plugins\b/);
	});
});
