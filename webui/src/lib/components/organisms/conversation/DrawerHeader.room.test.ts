import { describe, expect, it } from 'vitest';
import title from './DrawerTitle.svelte?raw';
import menu from './DrawerMenu.svelte?raw';
import subtitle from './HeaderSubtitle.svelte?raw';
import badges from '../sessioncard/Badges.svelte?raw';

const markup = menu.slice(menu.indexOf('</script>'));
const items = menu.slice(menu.indexOf('const overflowItems'), menu.indexOf(']);', menu.indexOf('const overflowItems')));

describe('drawer header room control', () => {
	it('keeps no room trigger in the title row', () => {
		expect(title).not.toContain('<Popover');
		expect(title).not.toContain('RoomMenu');
		expect(title).not.toContain('roomtrigger');
	});

	it('names the room nowhere but in the menu', () => {
		for (const part of [title, subtitle, badges]) expect(part).not.toMatch(/room_name|RoomBadge/);
		expect(items).toContain('m.rooms_badge_title({ room: session.room_name })');
	});

	it('offers the room picker from the ⋯ menu', () => {
		expect(items).toContain('m.rooms_menu_action()');
		expect(items).toContain('onselect: () => (roomOpen = true)');
	});

	it('opens the shared RoomMenu from that entry', () => {
		const modal = markup.slice(markup.indexOf('{#if roomOpen}'));
		expect(modal).toContain('<RoomMenu');
		expect(modal).toContain('current={session.room_id ?? null}');
		expect(modal).toContain('onsetroom?.(session.id, pick)');
	});
});
