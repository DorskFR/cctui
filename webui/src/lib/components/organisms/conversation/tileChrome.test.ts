import { describe, expect, it } from 'vitest';
import { MIN_PANE_CHROME, MIN_PANE_HEIGHT } from '#lib/tiles.ts';
import header from './DrawerHeader.svelte?raw';
import menu from './DrawerMenu.svelte?raw';
import composer from './ConversationComposer.svelte?raw';
import pane from '../ConversationPane.svelte?raw';

const markup = header.slice(header.indexOf('</script>'));

describe('a tile wears one row of header chrome', () => {
	it('is the pane that asks for it, drawer untouched', () => {
		expect(pane).toContain("const tile = $derived(chrome === 'tile');");
		expect(pane).toContain('compact={tile}');
		expect(header).toContain('compact = false');
		expect(composer).toContain('compact = false');
	});

	it('drops the subtitle and the provider pill', () => {
		expect(markup).toMatch(/\{#if !compact\}\s*<HeaderMeta/);
		expect(markup).toMatch(/\{#if !compact\}\s*<HeaderSubtitle/);
	});

	it('puts interrupt and archive behind the ⋯ menu instead of the bar', () => {
		expect(header).toContain('{#if !archived && !compact}');
		const start = menu.indexOf('const overflowItems');
		const items = menu.slice(start, menu.indexOf(']);', start));
		expect(items).toContain("...(!archived\n\t\t\t\t? [\n\t\t\t\t\t\t{\n\t\t\t\t\t\t\tlabel: m.drawer_interrupt_label()");
		expect(items).toContain("icon: 'stop' as const");
		expect(items).toContain("icon: 'archive' as const");
	});

	it('keeps the bar in its collapsed density whatever a tile measures', () => {
		expect(header).toContain('$derived(compact || barWidth < COLLAPSE_BELOW)');
	});

	it('drops the Assistant/User/Tools filter bar', () => {
		expect(pane).toContain('{#if !tile}');
		const gated = pane.slice(pane.indexOf('{#if !tile}'));
		expect(gated.slice(0, gated.indexOf('{/if}'))).toContain('<DrawerToolbar');
	});
});

describe('a tile composer is one line until focused', () => {
	it('folds only in a tile, and unfolds on focus or while voice runs', () => {
		expect(composer).toContain(
			'const folded = $derived.by(() => compact && !focused && !voiceLive && !dictation.active);'
		);
		expect(composer).toMatch(/onfocusin=\{\(\) => \{\s*focused = true;/);
		expect(composer).toContain('onfocusout={() => (focused = false)}');
	});

	it('hides the extra rows while folded, keeping the input and send', () => {
		expect(composer).toContain('class:hidden={folded}');
		expect(composer).toContain('{#if coldOffer && !folded}');
		expect(composer).toContain('leading={(supportsAttachments || voiceEnabled) && !folded ? leadingTools : undefined}');
		expect(composer).toContain('rows={1}');
	});
});

describe('the pane floor follows the lighter chrome', () => {
	it('is the one-row chrome plus a readable transcript', () => {
		expect(MIN_PANE_CHROME).toBeLessThanOrEqual(160);
		expect(MIN_PANE_HEIGHT).toBeLessThan(260);
	});
});
