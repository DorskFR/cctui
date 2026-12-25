import { describe, expect, it } from 'vitest';
import { messageText } from './messageText';

describe('messageText', () => {
	it('shows what another session wrote, not its wrapper', () => {
		expect(messageText('<cctui-room name="checkout" from="api">\nUse 400.\n</cctui-room>')).toBe('Use 400.');
		expect(messageText('<cctui-peer-message from="a1"> Done. </cctui-peer-message>')).toBe('Done.');
		expect(messageText('<cctui-room-joined name="checkout">\nYou have been added')).toBe('You have been added');
	});

	it('leaves everything else as it is', () => {
		for (const text of ['Use <cctui-room> here', '<b>bold</b>', 'plain', '<cctui-room name="cut of'])
			expect(messageText(text)).toBe(text);
		expect(messageText(null)).toBeNull();
		expect(messageText('')).toBeNull();
	});
});
