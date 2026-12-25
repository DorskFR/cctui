import { describe, expect, it } from 'vitest';
import drawer from './ConversationDrawer.svelte?raw';
import pane from './ConversationPane.svelte?raw';
import model from './conversation/paneModel.svelte.ts?raw';

describe('ConversationDrawer is only the panel', () => {
	it('delegates every conversation internal to the pane', () => {
		expect(drawer).toContain('<ConversationPane');
		expect(drawer).toContain('chrome="drawer"');
		for (const gone of [
			'ConversationStream',
			'DrawerToolbar',
			'ConversationComposer',
			'ForkModal',
			'MessagePins'
		]) {
			expect(drawer, gone).not.toContain(gone);
		}
	});

	it('keeps the panel geometry and the scroll lock in the drawer', () => {
		expect(drawer).toContain('<ResizablePanel');
		expect(drawer).toContain('fullWidthBelow="959px"');
		expect(drawer).toContain('widthKey="cctui_drawer_width"');
		expect(drawer).toContain('lockDocumentScroll()');
		expect(pane, 'the pane must not lock the page scroll').not.toContain('lockDocumentScroll');
		expect(pane).not.toContain('ResizablePanel');
	});
});

describe('ConversationPane chrome', () => {
	it('is the positioning context of its overlays', () => {
		const css = pane.slice(pane.indexOf('<style>'));
		expect(css).toMatch(/\.conv-pane \{[^}]*position: relative;/);
	});

	it('says when the answer to a permission was not sent', () => {
		expect(pane).toContain('if (!sent) toasts.error(m.waiting_not_sent());');
	});

	it('holds the session open for the notifier while it is mounted', () => {
		expect(model).toContain('notify.holdOpen(this.id)');
	});

	it('remounts the composer when the view leaves the line, and carries the draft only along it', () => {
		const markup = pane.slice(pane.indexOf('</script>'));
		const at = markup.indexOf('<ConversationComposer');
		const open = markup.lastIndexOf('{#key', at);
		expect(open).toBeGreaterThan(-1);
		expect(markup.slice(open, at).trim()).toBe('{#key p.viewKey}');
		const end = markup.indexOf('{/key}', at);
		expect(end).toBeGreaterThan(at);
		expect(markup.slice(at, end)).toContain(
			'carriesDraft={(from, to) => p.line.members.has(from) && p.line.members.has(to)}'
		);
	});

	it('adds no :global override', () => {
		expect(pane).not.toContain(':global(');
		expect(drawer).not.toContain(':global(');
	});
});
