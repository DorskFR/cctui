import { describe, expect, it } from 'vitest';
import header from './DrawerHeader.svelte?raw';
import menu from './DrawerMenu.svelte?raw';
import toolbar from './DrawerToolbar.svelte?raw';
import panels from './toolbarPanels.ts?raw';
import keys from './headerKeys.ts?raw';
import pane from '../ConversationPane.svelte?raw';
import meta from './HeaderMeta.svelte?raw';
import footer from '../sessioncard/Footer.svelte?raw';

const items = () => {
	const start = menu.indexOf('const overflowItems');
	expect(start).toBeGreaterThan(-1);
	return menu.slice(start, menu.indexOf(']);', start));
};

const markup = () => header.slice(header.indexOf('</script>'));
const menuMarkup = () => menu.slice(menu.indexOf('</script>'));

describe('drawer header ⋯ menu', () => {
	it('renders its own always-present menu, not the collapse-only kit overflow', () => {
		expect(menuMarkup()).toContain('<Menu label={m.drawer_more_actions()} items={overflowItems}');
		expect(markup()).not.toMatch(/<Toolbar[^>]*\bitems=/);
		const menuAt = markup().indexOf('<DrawerMenu');
		const lastIf = markup().lastIndexOf('{#if', menuAt);
		const lastEnd = markup().lastIndexOf('{/if}', menuAt);
		expect(lastEnd).toBeGreaterThan(lastIf);
	});

	it('holds copy link and fork permanently, and no terminal entry', () => {
		const list = items();
		expect(list).toContain('m.drawer_copy_link_label()');
		expect(list).toContain('m.drawer_fork_label()');
		expect(list).toContain('pressed: onforkselect ? forkSelectActive : undefined');
		expect(list).not.toContain('m.drawer_terminal_label()');
		expect(list).not.toContain('terminal');
		expect(header).not.toContain('onterminal');
		expect(menu).not.toContain('onterminal');
	});

	it('offers search in ⋯ at every width', () => {
		expect(items()).toMatch(/\.\.\.\(onsearch\s*\?/);
		expect(menu).not.toMatch(/\bcollapsed\b/);
	});

	it('does not render the menu actions inline', () => {
		for (const icon of ['link', 'markdown', 'download', 'fork']) {
			expect(markup(), icon).not.toMatch(new RegExp(`<IconButton[^>]*icon="${icon}"`));
		}
	});

	it('gives every entry an icon, checkable ones included', () => {
		const entries = items()
			.split(/\blabel:/)
			.slice(1);
		expect(entries.length).toBeGreaterThanOrEqual(6);
		for (const e of entries) expect(e, e.slice(0, 40)).toMatch(/\bicon:/);
		expect(items()).toContain("icon: 'recycle' as const");
		expect(menu).toMatch(/followupItem = \$derived<MenuItem \| null>\([\s\S]*?icon: 'arrow-right'/);
	});

	it('anchors the tour on the menu trigger', () => {
		expect(menuMarkup()).toContain('data-journey="actions"');
		expect(markup()).not.toContain('data-journey="fork"');
	});

	it('wires the terminal to the toolbar, not the header', () => {
		const head = pane.slice(pane.indexOf('<DrawerHeader'), pane.indexOf('/>', pane.indexOf('<DrawerHeader')));
		const bar = pane.slice(pane.indexOf('<DrawerToolbar'), pane.indexOf('/>', pane.indexOf('<DrawerToolbar')));
		expect(head).not.toContain('terminal');
		expect(bar).toContain('{terminalOpen}');
		expect(bar).toContain('ontoggleTerminal=');
		expect(panels).toContain("'data-journey': 'terminal'");
		expect(toolbar).toContain('panelItems(');
	});

	it('offers find-in-conversation only from ⋯ and the chord, not inline', () => {
		expect(markup()).not.toMatch(/<IconButton[^>]*icon="search"/);
		expect(items().split('m.conversation_search_label()')).toHaveLength(2);
	});

	it('binds ⌘F / Ctrl+F to the find bar and gives it first refusal on Escape', () => {
		expect(keys).toContain('isFindChord(e)');
		expect(header).toContain('runHeaderKey(');
		expect(header).toContain('onescapeaction: onescapeaction ?? onclose');
	});

	it('holds pin and labels in the Organize group, a labels modal behind the entry', () => {
		const session = items().slice(items().indexOf('group(m.drawer_menu_group_organize()'));
		expect(session.indexOf('icon: \'star\' as const')).toBeGreaterThan(-1);
		expect(session.indexOf('icon: \'star\' as const')).toBeLessThan(session.indexOf('m.drawer_rename()'));
		expect(session).toContain('pressed: session.pinned');
		expect(session).toMatch(/\.\.\.\(onpin\s*\?/);
		expect(session).toMatch(/\.\.\.\(labels\?\.onAttachLabel\s*\?/);
		expect(session).toContain("icon: 'tag' as const, onselect: () => (labelsOpen = true)");
		expect(menuMarkup()).toMatch(/\{#if labelsOpen && labels\}\s*<Modal title=\{m\.sessions_labels_menu\(\)\}/);
		expect(menuMarkup()).toContain('<HeaderLabels {session} handlers={labels} />');
	});

	it('adds no :global override', () => {
		expect(header).not.toContain(':global(');
		expect(menu).not.toContain(':global(');
	});
});

describe('issue linking', () => {
	it('is gone: no menu entry, link modal, or detected-id chip; labels are the only tagging', () => {
		expect(items()).not.toContain('plugin_issue_menu');
		expect(header).not.toContain('IssueLinkModal');
		expect(header).not.toContain('detectedIssue');
		expect(meta).not.toContain('PluginChips');
		expect(footer).not.toContain('PluginChips');
	});
});
