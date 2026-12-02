import { describe, expect, it } from 'vitest';
import menu from './DrawerMenu.svelte?raw';
import en from '../../../../../messages/en.json?raw';
import fr from '../../../../../messages/fr.json?raw';

const items = menu.slice(menu.indexOf('const overflowItems'), menu.indexOf(']);', menu.indexOf('const overflowItems')));
const at = (s: string) => {
	const i = items.indexOf(s);
	expect(i, s).toBeGreaterThan(-1);
	return i;
};

describe('drawer ⋯ menu groups', () => {
	it('runs Organize · Continue · Share · Collaborate · End in that order', () => {
		const groups = ['organize', 'continue', 'share', 'collaborate', 'end'].map((g) => at(`group(m.drawer_menu_group_${g}()`));
		expect([...groups].sort((a, b) => a - b)).toEqual(groups);
	});

	it('files each action under its group', () => {
		const order = [
			'group(m.drawer_menu_group_organize()',
			'm.conversation_search_label()',
			'm.sessions_pin_aria()',
			'm.sessions_labels_menu()',
			'm.drawer_rename()',
			'group(m.drawer_menu_group_continue()',
			'm.drawer_fork_label()',
			'm.drawer_keepalive_label()',
			'group(m.drawer_menu_group_share()',
			'm.drawer_copy_link_label()',
			'm.drawer_copy_markdown_label()',
			'm.drawer_export_label()',
			'group(m.drawer_menu_group_collaborate()',
			'm.rooms_menu_action()',
			'm.cctuiverse_menu_invite()',
			'm.cctuiverse_menu_join()',
			'group(m.drawer_menu_group_end()',
			'm.drawer_interrupt_label()',
			'm.drawer_archive()'
		].map(at);
		expect([...order].sort((a, b) => a - b)).toEqual(order);
	});

	it('keeps Keep cache warm out of the group that ends the session', () => {
		const end = items.slice(at('group(m.drawer_menu_group_end()'));
		expect(end).not.toContain('m.drawer_keepalive_label()');
		expect(end.match(/label: m\.\w+\(\)/g)).toEqual(['label: m.drawer_interrupt_label()', 'label: m.drawer_archive()']);
	});

	it('keeps Stop in ⋯ whenever the session is live, whatever stream.working says', () => {
		const stop = items.lastIndexOf('...(', at('m.drawer_interrupt_label()'));
		expect(items.slice(stop)).toMatch(/^\.\.\.\(!archived\s*\?/);
		expect(menu).not.toMatch(/\bworking\b/);
	});

	it('heads a group with a non-focusable row and drops an empty group', () => {
		expect(menu).toContain('label, control: groupHeading }, ...items] : [];');
		expect(menu).toContain('return items.length ?');
		const heading = menu.slice(menu.indexOf('{#snippet groupHeading'), menu.indexOf('{/snippet}', menu.indexOf('{#snippet groupHeading')));
		expect(heading).not.toMatch(/<button|tabindex/);
	});

	it('translates every group heading', () => {
		for (const msgs of [en, fr]) {
			const json = JSON.parse(msgs);
			for (const g of ['organize', 'continue', 'share', 'collaborate', 'end']) expect(json[`drawer_menu_group_${g}`]).toBeTruthy();
		}
	});
});
